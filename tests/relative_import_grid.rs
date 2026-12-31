//! `import .x` names a module beside the importing file: `x.chz` or the directory `x/`. Grid: import
//! form x where the importing file is x with and without `chezzi.toml`. Every cell must give the same
//! output, from every working directory: where a run starts changes nothing.

use std::path::Path;
use std::process::Command;

use crate::support::tmp_dir::TmpDir;

const UTIL: &str = "fn sq(x: int) -> int {\n    return x * x\n}\n";

fn chezzi(dir: &Path, args: &[&str]) -> (String, String, bool) {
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

fn ok(out: &str) -> (String, String, bool) {
    (out.to_string(), String::new(), true)
}

/// `(the import, the call that prints 9)`. The importer has `util.chz` and `sub/util.chz`,
/// `sub/dir/mod.chz` beside it.
const FORMS: [(&str, &str); 6] = [
    ("import .util", "util.sq(3)"),
    ("import .util as u", "u.sq(3)"),
    ("import sq from .util", "sq(3)"),
    ("import sq as s from .util", "s(3)"),
    ("import .sub.util", "util.sq(3)"),
    ("import .sub.dir", "dir.sq(3)"),
];

/// Where the importing file is, and how the program starts.
struct Importer {
    name: &'static str,
    /// The importing file.
    file: &'static str,
    /// `main.chz`, when the program does not start at `file`.
    main: Option<&'static str>,
    /// The root, where `chezzi.toml` goes in the cells with one.
    root: &'static str,
    /// The file that `chezzi run` gets.
    run: &'static str,
}

const IMPORTERS: [Importer; 7] = [
    Importer {
        name: "file in a directory",
        file: "services/billing/render.chz",
        main: Some("import show from services.billing.render\nshow()\n"),
        root: "",
        run: "main.chz",
    },
    Importer {
        name: "the same file, run directly",
        file: "services/billing/render.chz",
        main: None,
        root: "",
        run: "services/billing/render.chz",
    },
    Importer {
        name: "front file",
        file: "shapes/mod.chz",
        main: Some("import shapes\nshapes.show()\n"),
        root: "",
        run: "main.chz",
    },
    Importer {
        name: "entry at the root",
        file: "main.chz",
        main: None,
        root: "",
        run: "main.chz",
    },
    Importer {
        name: "file reached by a relative import",
        file: "services/billing/render.chz",
        main: Some("import show from .services.billing.render\nshow()\n"),
        root: "",
        run: "main.chz",
    },
    Importer {
        name: "directory whose name is no identifier",
        file: "my-dir/render.chz",
        main: None,
        root: "",
        run: "my-dir/render.chz",
    },
    Importer {
        name: "symlinked project",
        file: "real/app/render.chz",
        main: None,
        root: "real",
        run: "link/app/render.chz",
    },
];

fn write_siblings(t: &TmpDir, file: &str) {
    let dir = file.rsplit_once('/').map_or("", |(dir, _)| dir);
    for util in ["util.chz", "sub/util.chz", "sub/dir/mod.chz"] {
        t.write(format!("{dir}/{util}").trim_start_matches('/'), UTIL);
    }
}

#[test]
fn every_form_works_from_every_file() {
    let mut bad = Vec::new();
    for i in &IMPORTERS {
        for toml in [true, false] {
            for (import, call) in FORMS {
                let t = TmpDir::new();
                if toml {
                    t.write(
                        format!("{}/chezzi.toml", i.root).trim_start_matches('/'),
                        "",
                    );
                }
                write_siblings(&t, i.file);
                let body = match i.main {
                    Some(main) => {
                        t.write("main.chz", main);
                        format!("fn show() {{\n    print({call})\n}}\n")
                    }
                    None => format!("print({call})\n"),
                };
                t.write(i.file, &format!("{import}\n{body}"));
                std::os::unix::fs::symlink(t.join(i.root), t.join("link")).unwrap();
                let run = t.join(i.run);
                let run = run.to_str().unwrap();
                for cwd in [t.0.clone(), t.join(i.file).parent().unwrap().to_path_buf()] {
                    let got = chezzi(&cwd, &["run", run]);
                    if got != ok("9\n") {
                        bad.push(format!("{} x toml={toml} x {import}: {got:?}", i.name));
                    }
                }
            }
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// In a dependency, `.x` stays in the dependency. A local directory may have the name of an alias.
#[test]
fn a_dependency_file_imports_its_own_siblings() {
    let mut bad = Vec::new();
    for (import, call) in FORMS {
        for (file, from) in [
            ("dep/shapes.chz", "shapes"),
            ("dep/mod.chz", "shapes"),
            ("dep/inner/draw.chz", "shapes.inner.draw"),
        ] {
            let t = TmpDir::new();
            t.write(
                "app/chezzi.toml",
                "[dependencies]\nshapes = { path = \"../dep\" }\n",
            );
            t.write(
                "dep/chezzi.toml",
                "[dependencies]\nsub = { path = \"../other\" }\n",
            );
            t.write("other/chezzi.toml", "");
            write_siblings(&t, file);
            t.write(
                file,
                &format!("{import}\nfn show() {{\n    print({call})\n}}\n"),
            );
            t.write("app/util.chz", "fn sq(x: int) -> int {\n    return 0\n}\n");
            t.write(
                "app/main.chz",
                &format!("import show from {from}\nshow()\n"),
            );
            let got = chezzi(&t.join("app"), &["run", "main.chz"]);
            if got != ok("9\n") {
                bad.push(format!("{file} x {import}: {got:?}"));
            }
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// Runs `files` from `start` and gives `(stdout, stderr, success)`.
fn program(files: &[(&str, &str)], start: &str) -> (String, String, bool) {
    let t = TmpDir::new();
    t.write("chezzi.toml", "");
    for (rel, text) in files {
        t.write(rel, text);
    }
    chezzi(&t.0, &["run", start])
}

const MAIN: (&str, &str) = ("main.chz", "import services.a as _\n");

type Files = [(&'static str, &'static str)];

/// `(name, files, the whole stdout)`: each program runs with no warning.
#[test]
fn a_relative_path_and_a_root_path_are_one_module() {
    let cells: &[(&str, &Files, &str)] = &[
        (
            "the top level runs once",
            &[
                MAIN,
                (
                    "services/a.chz",
                    "import .b as x\nimport services.b\nx.P(1)\np: b.P = services.b.make()\nprint(p)\n",
                ),
                (
                    "services/b.chz",
                    "struct P {\n    n: int\n}\nfn make() -> P {\n    return P(1)\n}\nprint(\"b\")\n",
                ),
            ],
            "b\nP(n=1)\n",
        ),
        (
            "no part in the shared last segment rule",
            &[
                MAIN,
                (
                    "services/a.chz",
                    "import .math\nimport lib.math as m\nimport lib.deep\nprint(math.N, m.N, lib.deep.N)\n",
                ),
                ("services/math.chz", "N := 1\n"),
                ("lib/math.chz", "N := 2\n"),
                ("lib/deep.chz", "N := 3\n"),
            ],
            "1 2 3\n",
        ),
        (
            "a used import with the name of the directory",
            &[
                MAIN,
                (
                    "services/a.chz",
                    "import services from lib\nimport .b\nprint(services(), b.N)\n",
                ),
                ("services/b.chz", "N := 1\n"),
                ("lib.chz", "fn services() -> int {\n    return 7\n}\n"),
            ],
            "7 1\n",
        ),
        (
            "a macro from a module with a relative import",
            &[
                ("main.chz", "import inc from services.a\nprint(@inc(2))\n"),
                (
                    "services/a.chz",
                    "import std.meta\nimport add from .b\nimport .b as other\n\n\
                     @macro\nfn inc(e: std.meta.Expr) -> std.meta.Expr {\n    \
                     return @quote: add($(e)) + other.add(1)\n}\n",
                ),
                (
                    "services/b.chz",
                    "fn add(x: int) -> int {\n    return x + 1\n}\n",
                ),
            ],
            "5\n",
        ),
        (
            "a module wins over an enum of its name",
            &[
                (
                    "main.chz",
                    "enum Color {\n    Red\n}\nimport Red from .Color\nprint(Red())\nprint(Color.Red)\n",
                ),
                ("Color.chz", "fn Red() -> int {\n    return 9\n}\n"),
            ],
            "9\nRed\n",
        ),
    ];
    for (name, files, want) in cells {
        assert_eq!(program(files, "main.chz"), ok(want), "{name}");
    }
}

/// `(name, services/a.chz, what stderr must hold)`: each program fails, or warns.
#[test]
fn the_messages_name_what_the_user_writes() {
    let cells: &[(&str, &str, &[&str])] = &[
        (
            "the bound name is taken",
            "import std.math\nimport .math\nprint(math.PI)\n",
            &["'math' is already imported"],
        ),
        (
            "the bound name is taken by a module of the project",
            "import lib.math\nimport .math\nprint(math.N)\n",
            &["services/a.chz:2:", "'math' is already imported"],
        ),
        (
            "only the last segment is bound",
            "import .b\nprint(services.b.N)\n",
            &["binds only `b`", "`import services.b`"],
        ),
        (
            "no enum variant",
            "enum E {\n    V\n}\nimport V from .E\nprint(V)\n",
            &["cannot find module 'services.E'", "services/E.chz"],
        ),
        (
            "missing",
            "import .nope\n",
            &[
                "services/a.chz:1:1",
                "cannot find module 'services.nope'",
                "services/nope.chz",
            ],
        ),
        (
            "unused module",
            "import .b\n",
            &["unused import 'b'", "'import .b as _'"],
        ),
        (
            "unused name",
            "import N from .b\n",
            &["unused import 'N'", "'N as N'"],
        ),
        (
            "unused, with the name of the directory",
            "import .b as services\n",
            &["unused import 'services'", "'import .b as _'"],
        ),
        (
            "parent directory",
            "import ..b\n",
            &["services/a.chz:1:8", "write the path from the project root"],
        ),
        (
            "parent directory, from",
            "import N from ..b\n",
            &[
                "services/a.chz:1:15",
                "write the path from the project root",
            ],
        ),
        (
            "own front file",
            "import .mod\n",
            &["cannot import '.mod'", "write `import services`"],
        ),
        (
            "front file of a child",
            "import .sub.mod\n",
            &["cannot import '.sub.mod'", "write `import .sub`"],
        ),
        ("no path", "import .\n", &["expected identifier"]),
    ];
    let mut bad = Vec::new();
    for (name, a, want) in cells {
        let (_, err, _) = program(
            &[
                ("main.chz", "import services.a as _\n"),
                ("services/a.chz", a),
                ("services/b.chz", "N := 1\n"),
                ("services/math.chz", "N := 1\n"),
                ("lib/math.chz", "N := 1\n"),
                ("services/mod.chz", ""),
                ("services/sub/mod.chz", ""),
            ],
            "main.chz",
        );
        if !want.iter().all(|w| err.contains(w)) {
            bad.push(format!("{name}: {err}"));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// A path that has no spelling, or that starts with `std`, is an error that says so.
#[test]
fn a_directory_that_no_path_can_name() {
    for (dir, import, want) in [
        ("my-dir", "import .mod", "rename it to import it by name"),
        ("my-dir", "import .sub.mod", "write `import .sub`"),
        ("std", "import .b", "'std' is a reserved namespace"),
        ("std", "import N from .b", "'std' is a reserved namespace"),
    ] {
        let start = format!("{dir}/a.chz");
        let b = format!("{dir}/b.chz");
        let front = format!("{dir}/mod.chz");
        let sub = format!("{dir}/sub/mod.chz");
        let a = format!("{import}\n");
        let files = [
            (&*start, &*a),
            (&*b, "N := 1\n"),
            (&*front, ""),
            (&*sub, ""),
        ];
        let (_, err, ok) = program(&files, &start);
        assert!(!ok && err.contains(want), "{dir}, {import}: {err}");
    }
    // `.std` at the root: the namespace is no local directory.
    for import in ["import .std", "import math from .std", "import .std.math"] {
        let main = format!("{import}\n");
        let (_, err, ok) = program(&[("main.chz", &main), ("std.chz", "")], "main.chz");
        assert!(
            !ok && err.contains("'std' is a reserved namespace"),
            "{import}: {err}"
        );
    }
}

/// `.x` never means a dependency, also when the file is missing.
#[test]
fn an_alias_does_not_catch_a_relative_path() {
    let t = TmpDir::new();
    t.write(
        "app/chezzi.toml",
        "[dependencies]\ntool = { path = \"../dep\" }\n",
    );
    t.write("dep/chezzi.toml", "");
    t.write("dep/tool.chz", "N := 1\n");
    t.write("app/main.chz", "import .tool\nprint(tool.N)\n");
    let (_, err, ok_) = chezzi(&t.join("app"), &["run", "main.chz"]);
    assert!(!ok_ && err.contains("app/tool.chz"), "{err}");
    t.write("app/tool.chz", "N := 2\n");
    assert_eq!(chezzi(&t.join("app"), &["run", "main.chz"]), ok("2\n"));
}

/// A file that is a link out of the project has no path from the root, so the error says why.
#[test]
fn a_file_outside_the_root_has_no_relative_import() {
    let t = TmpDir::new();
    t.write("app/chezzi.toml", "");
    t.write("app/main.chz", "import a\n");
    t.write("out/a.chz", "import .b\n");
    t.write("out/b.chz", "");
    std::os::unix::fs::symlink(t.join("out/a.chz"), t.join("app/a.chz")).unwrap();
    let (_, err, ok) = chezzi(&t.join("app"), &["run", "main.chz"]);
    assert!(
        !ok && err.contains("out/a.chz") && err.contains("not under the project root"),
        "{err}"
    );
}
