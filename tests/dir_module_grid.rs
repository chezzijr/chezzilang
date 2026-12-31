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

/// A path and its text.
type File = (&'static str, &'static str);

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

/// An import that fails although the module is near names the import, or the file, that works.
#[test]
fn a_near_miss_names_the_fix() {
    const NO_FRONT: &str = "add a mod.chz to it";
    let shapes = |front: &'static str| {
        vec![
            ("shapes/mod.chz", front),
            ("shapes/circle.chz", AREA),
            ("shapes/_hidden.chz", AREA),
        ]
    };
    let used = "import shapes\nprint(shapes.circle.area(3))\n";
    // (name, files, a part of the error, a text that must not be in it)
    let cells: Vec<(&str, Vec<File>, &str, &str)> = vec![
        (
            "a file beside the importer",
            vec![
                ("main.chz", "import d.a\n"),
                ("d/a.chz", "import util\n"),
                ("d/util.chz", AREA),
            ],
            "it is beside this file: write `.util`",
            "chezzi.toml",
        ),
        (
            "a directory beside the importer",
            vec![
                ("main.chz", "import d.a\n"),
                ("d/a.chz", "import area from util.deep\n"),
                ("d/util/deep/mod.chz", AREA),
            ],
            "it is beside this file: write `.util.deep`",
            "chezzi.toml",
        ),
        (
            "no front file",
            vec![("main.chz", "import shapes\n"), ("shapes/circle.chz", AREA)],
            NO_FRONT,
            "chezzi.toml",
        ),
        (
            "no front file, relative",
            vec![
                ("main.chz", "import .shapes\n"),
                ("shapes/circle.chz", AREA),
            ],
            NO_FRONT,
            "chezzi.toml",
        ),
        (
            "nothing near",
            vec![("main.chz", "import shapes\n")],
            "cannot find module 'shapes'",
            "write `",
        ),
        (
            "not passed on",
            [shapes(""), vec![("main.chz", used)]].concat(),
            "module 'shapes' has no member 'circle'; it is a module of its own: write `import shapes.circle` and use `circle`",
            "imports",
        ),
        (
            "not passed on, from",
            [
                shapes(""),
                vec![("main.chz", "import circle from shapes\n")],
            ]
            .concat(),
            "write `import shapes.circle` and use `circle`",
            "imports",
        ),
        (
            "a plain file beside its directory",
            vec![
                ("shapes.chz", ""),
                ("shapes/circle.chz", AREA),
                ("main.chz", used),
            ],
            "write `import shapes.circle` and use `circle`",
            "imports",
        ),
        (
            "not passed on, in a dependency",
            vec![
                ("chezzi.toml", "[dependencies]\ndep = { path = \"lib\" }\n"),
                ("lib/chezzi.toml", ""),
                ("lib/mod.chz", ""),
                ("lib/circle.chz", AREA),
                ("main.chz", "import dep\nprint(dep.circle.area(3))\n"),
            ],
            "write `import dep.circle`",
            "imports",
        ),
        (
            "a private module",
            [
                shapes(""),
                vec![("main.chz", "import shapes\nprint(shapes._hidden.area(3))\n")],
            ]
            .concat(),
            "module 'shapes' has no member '_hidden'",
            "write `",
        ),
        (
            "no such module",
            [
                shapes(""),
                vec![("main.chz", "import shapes\nprint(shapes.cube.area(3))\n")],
            ]
            .concat(),
            "module 'shapes' has no member 'cube'",
            "write `",
        ),
    ];
    let mut bad = Vec::new();
    for (name, files, want, not) in cells {
        let t = TmpDir::new();
        for (rel, text) in files {
            t.write(rel, text);
        }
        let (_, err, ok) = run(&t.0, &["run", "main.chz"]);
        if ok || !err.contains(want) || err.contains(not) {
            bad.push(format!("{name}: {err}"));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// The hint for a module that is not passed on works when the program follows it, however the program
/// names the directory.
#[test]
fn the_hint_for_a_module_below_works() {
    const DEP: (&str, &str) = (
        "chezzi.toml",
        "[dependencies]\ndep = { path = \"lib\" }\nshapes = { path = \"lib\" }\n",
    );
    let mut bad = Vec::new();
    // (the start file, its import, the name it binds, what the hint must say to import)
    for (start, import, bound, fix) in [
        ("main.chz", "import a.shapes", "shapes", "a.shapes.circle"),
        ("main.chz", "import a.shapes as s", "s", "a.shapes.circle"),
        ("a/x.chz", "import .shapes", "shapes", "a.shapes.circle"),
        ("main.chz", "import dep", "dep", "dep.circle"),
        // `shapes` is a dependency too, so only the relative path names the directory.
        ("main.chz", "import .shapes", "shapes", ".shapes.circle"),
    ] {
        let t = TmpDir::new();
        for (rel, text) in [
            DEP,
            ("lib/chezzi.toml", ""),
            ("lib/mod.chz", ""),
            ("lib/circle.chz", AREA),
            ("a/shapes/mod.chz", ""),
            ("a/shapes/circle.chz", AREA),
            ("shapes/mod.chz", ""),
            ("shapes/circle.chz", AREA),
        ] {
            t.write(rel, text);
        }
        t.write(start, &format!("{import}\nprint({bound}.circle.area(3))\n"));
        let (_, err, ok) = run(&t.0, &["run", start]);
        let hint = format!("write `import {fix}` and use `circle`");
        t.write(start, &format!("import {fix}\nprint(circle.area(3))\n"));
        let followed = run(&t.0, &["run", start]);
        if ok || !err.contains(&hint) || followed != ("9\n".into(), String::new(), true) {
            bad.push(format!("{start}, {import}: {err}{followed:?}"));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// No hint where following it would fail.
#[test]
fn no_hint_that_does_not_work() {
    let dep = "[dependencies]\ndep = { path = \"lib\" }\n";
    // (name, files, the start file, a part of the error)
    let cells: &[(&str, &[File], &str, &str)] = &[
        (
            "the front file of a dependency",
            &[
                ("lib/mod.chz", ""),
                ("main.chz", "import dep\nprint(dep.mod)\n"),
            ],
            "main.chz",
            "module 'dep' has no member 'mod'",
        ),
        (
            "the front file, from",
            &[
                ("shapes/mod.chz", ""),
                ("main.chz", "import mod from shapes\n"),
            ],
            "main.chz",
            "module 'shapes' has no member 'mod'",
        ),
        (
            "a directory that a dependency's alias does not name",
            &[("lib/dep/x.chz", ""), ("main.chz", "import dep\n")],
            "main.chz",
            "cannot find module 'dep'",
        ),
        (
            "the importer itself",
            &[("d/a.chz", "import a\n")],
            "d/a.chz",
            "cannot find module 'a'",
        ),
        (
            "the reader itself",
            &[
                ("shapes.chz", ""),
                ("shapes/circle.chz", "import shapes\nprint(shapes.circle)\n"),
            ],
            "shapes/circle.chz",
            "module 'shapes' has no member 'circle'",
        ),
    ];
    let mut bad = Vec::new();
    for (name, files, start, want) in cells {
        let t = TmpDir::new();
        t.write("chezzi.toml", dep);
        t.write("lib/chezzi.toml", "");
        for (rel, text) in *files {
            t.write(rel, text);
        }
        let (_, err, ok) = run(&t.0, &["run", start]);
        if ok || !err.contains(want) || err.contains("write `") || err.contains("add a mod.chz") {
            bad.push(format!("{name}: {err}"));
        }
    }
    // A link to a file outside the project has no relative imports.
    let t = TmpDir::new();
    t.write("p/chezzi.toml", "");
    t.write("p/main.chz", "import d.a\n");
    t.write("out/a.chz", "import util\n");
    t.write("out/util.chz", "");
    std::os::unix::fs::symlink(t.join("out"), t.join("p/d")).unwrap();
    let (_, err, _) = run(&t.join("p"), &["run", "main.chz"]);
    if !err.contains("cannot find module 'util'") || err.contains("write `") {
        bad.push(format!("link: {err}"));
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}
