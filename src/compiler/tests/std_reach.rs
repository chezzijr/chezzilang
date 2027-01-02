//! TICKET-265 — a std import checks and compiles only the std fns the program reaches. The module
//! graph owns the answer ([`crate::resolver::ModuleGraph::skips_fn_body`]); these tests pin it per
//! import shape, then read it back from the checker's body count and the compiled protos.

use super::*;

use crate::test_support::TmpDir;

fn graph_of(src: &str) -> crate::resolver::ModuleGraph {
    let t = TmpDir::new();
    t.write("chezzi.toml", "[project]\nname = \"g\"\n");
    let entry = t.write("main.chz", src);
    crate::resolver::build_graph(&entry).expect("graph should build")
}

fn module<'g>(
    graph: &'g crate::resolver::ModuleGraph,
    dotted: &[&str],
) -> &'g crate::resolver::LoadedModule {
    graph
        .modules
        .iter()
        .find(|m| m.dotted == dotted)
        .unwrap_or_else(|| panic!("the graph has no module {dotted:?}"))
}

/// The top-level fn names of `lm` the graph keeps (checks and compiles).
fn kept_fns(
    graph: &crate::resolver::ModuleGraph,
    lm: &crate::resolver::LoadedModule,
) -> Vec<String> {
    lm.ast
        .stmts
        .iter()
        .filter_map(|s| match &s.kind {
            StmtKind::Fn(decl) if !graph.skips_fn_body(lm, &decl.name) => Some(decl.name.clone()),
            _ => None,
        })
        .collect()
}

/// One row: a program, a std module, the fns of that module it must keep, and the fns it must skip.
struct Row {
    src: &'static str,
    module: &'static [&'static str],
    kept: &'static [&'static str],
    skipped: &'static [&'static str],
}

const ROWS: &[Row] = &[
    // from-import
    Row {
        src: "import join from std.binary\nprint(join([], b\"\"))\n",
        module: &["std", "binary"],
        kept: &["join"],
        skipped: &["split_at", "strip_prefix", "starts_with"],
    },
    // alias import, qualified call
    Row {
        src: "import std.binary as b\nprint(b.join([], b\"\"))\n",
        module: &["std", "binary"],
        kept: &["join"],
        skipped: &["lstrip", "strip_prefix"],
    },
    // whole-module import, qualified call
    Row {
        src: "import std.binary\nprint(binary.join([], b\"\"))\n",
        module: &["std", "binary"],
        kept: &["join"],
        skipped: &["split_at"],
    },
    // a name inside an f-string hole
    Row {
        src: "import std.binary as b\nprint(\"{b.join([], b\"\")}\")\n",
        module: &["std", "binary"],
        kept: &["join"],
        skipped: &["lstrip"],
    },
    // a name only in a comment reaches nothing
    Row {
        src: "import std.binary as b\n# b.lstrip\nprint(1)\n",
        module: &["std", "binary"],
        kept: &[],
        skipped: &["lstrip"],
    },
    // transitive, same module: `strip_prefix` calls `starts_with`
    Row {
        src: "import std.binary as b\nprint(b.strip_prefix(b\"ab\", b\"a\"))\n",
        module: &["std", "binary"],
        kept: &["strip_prefix", "starts_with"],
        skipped: &["lstrip"],
    },
    // transitive, across modules: `http.json` calls std.json's `stringify`
    Row {
        src: "import std.http as h\nimport Json from std.json\nprint(h.json(200, Json.Null).status)\n",
        module: &["std", "json"],
        kept: &["stringify"],
        skipped: &["is_null"],
    },
    // a codec fn that reaches no std.json fn — but `JsonSink.str` is a STRUCT METHOD, and a gated
    // module's non-fn statements are roots (rule 2), so its `json.escape` keeps std.json's `escape`
    // for any codec import
    Row {
        src: "import std.codec as c\nimport Json from std.json\n_ := c.json_decoder(Json.Null)\n",
        module: &["std", "json"],
        kept: &["escape"],
        skipped: &["is_null"],
    },
    // the word names a fn of a module the program does not import: std.json's stays unreached
    Row {
        src: "import std.http as h\nfn is_null() -> bool {\n    return h.text(200, \"\").status == 200\n}\nprint(is_null())\n",
        module: &["std", "json"],
        kept: &[],
        skipped: &["is_null"],
    },
    // `json.decode[T]` reads std.json's `parse` slot, a name the program never spells
    Row {
        src: "import std.json as json\nstruct P {\n    x: int\n}\nmatch json.decode[P](\"{{\\\"x\\\": 1}}\") {\n    ?p: print(p.x)\n    !e: print(e)\n}\n",
        module: &["std", "json"],
        kept: &["parse"],
        skipped: &["is_null"],
    },
    // a fn used as a value, never called by name
    Row {
        src: "import max from std.cmp\nf := max[int]\nprint(f(3, 4))\n",
        module: &["std", "cmp"],
        kept: &["max"],
        skipped: &["min", "clamp"],
    },
    // reached only from a method body: `Duration.str` calls `_fmt_pos`
    Row {
        src: "import std.duration as d\nprint(d.millis(1500).str())\n",
        module: &["std", "duration"],
        kept: &["millis", "_fmt_pos"],
        skipped: &["parse", "since"],
    },
    // a file-backed native module is not gated: `_wrap_many`, a bodied helper only the wrappers
    // reach, is kept
    Row {
        src: "import std.fs\nprint(fs.exists(\"x\"))\n",
        module: &["std", "fs"],
        kept: &["_wrap_many"],
        skipped: &[],
    },
    // reached only from a closure: the fn `memoize1` returns calls `_memo_get`
    Row {
        src: "import std.concurrency.sync as memoize\nprint(memoize.memoize1(fn(k: int) -> int: k)(2))\n",
        module: &["std", "concurrency", "sync"],
        kept: &["memoize1", "_memo_get"],
        skipped: &[],
    },
    // the same import with no call: the closure's callee stays unreached
    Row {
        src: "import std.concurrency.sync as memoize\nprint(1)\n",
        module: &["std", "concurrency", "sync"],
        kept: &[],
        skipped: &["memoize1", "_memo_get"],
    },
];

#[test]
fn std_fn_reach_grid() {
    let mut red = Vec::new();
    for row in ROWS {
        let graph = graph_of(row.src);
        let lm = module(&graph, row.module);
        let kept = kept_fns(&graph, lm);
        for name in row.kept {
            if !kept.iter().any(|k| k == name) {
                red.push(format!("{:?}: {name} skipped; kept {kept:?}", row.src));
            }
        }
        for name in row.skipped {
            if kept.iter().any(|k| k == name) {
                red.push(format!("{:?}: {name} kept; kept {kept:?}", row.src));
            }
        }
    }
    assert!(
        red.is_empty(),
        "{} red cells:\n{}",
        red.len(),
        red.join("\n")
    );
}

#[test]
fn a_std_import_checks_only_the_reached_bodies() {
    let graph = graph_of("import format from std.csv\nprint(format([]))\n");
    let bodies = crate::checker::check_graph_counting_fn_bodies(&graph);
    // Only `format` and the two helpers it calls: `parse` is not reached, and `Error.origin` is a default
    // no source names, so its body is skipped.
    assert_eq!(bodies, 3, "checked {bodies} fn bodies");
}

#[test]
fn a_std_import_compiles_only_the_reached_fns() {
    let graph = graph_of("import format from std.csv\nprint(format([]))\n");
    let program = compile_graph(&graph).expect("compile");
    let names: Vec<&str> = program
        .protos
        .iter()
        .map(|p| p.name.as_str())
        .filter(|n| !n.starts_with('<'))
        .collect();
    // Only the reached std fns; an unreached protocol default gets no proto.
    assert_eq!(
        names,
        ["_needs_quote", "_quote_field", "format"],
        "compiled protos {names:?}"
    );
}

/// A std protocol default is reached only by a spelling `.<name>`: a type that lists the protocol
/// but never calls the default pays neither a checked body nor a proto.
#[test]
fn a_std_default_is_compiled_and_checked_only_when_spelled() {
    let base = "import Sized from std.collections\nstruct S(Sized) {\n    n: int\n    fn len(self) -> int {\n        return self.n\n    }\n}\n";
    let cases: Vec<(String, Vec<&str>)> = vec![
        ("print(1)\n".to_string(), vec![]),
        (format!("{base}print(S(1).len())\n"), vec![]),
        (
            format!("{base}print(S(1).is_empty())\n"),
            vec!["Sized.is_empty"],
        ),
        (
            "import Eq from std.cmp\nprint((1).ne(2))\n".to_string(),
            vec!["Eq.ne"],
        ),
    ];
    for (src, want) in &cases {
        let graph = graph_of(src);
        let program = compile_graph(&graph).expect("compile");
        let defaults: Vec<&str> = program
            .protos
            .iter()
            .map(|p| p.name.as_str())
            .filter(|n| ["Sized.is_empty", "Eq.ne", "Error.origin"].contains(n))
            .collect();
        assert_eq!(
            defaults.as_slice(),
            want.as_slice(),
            "{src:?}: compiled defaults {defaults:?}"
        );
    }
    let listed = graph_of(&format!("{base}print(S(1).len())\n"));
    let called = graph_of(&format!("{base}print(S(1).is_empty())\n"));
    let a = crate::checker::check_graph_counting_fn_bodies(&listed);
    let b = crate::checker::check_graph_counting_fn_bodies(&called);
    assert_eq!(
        b,
        a + 1,
        "an unspelled default body was checked: {a} vs {b}"
    );
}

/// The entry module keeps every fn, a std file included: `chezzi check std/iter.chz` checks
/// each body.
#[test]
fn a_std_entry_keeps_every_fn() {
    let path = crate::resolver::std_root().join("iter.chz");
    let graph = crate::resolver::build_graph(&path).expect("graph should build");
    let lm = graph.modules.last().expect("the entry");
    let all = lm
        .ast
        .stmts
        .iter()
        .filter(|s| matches!(s.kind, StmtKind::Fn(_)))
        .count();
    assert!(all > 0, "the entry declares no fn");
    assert_eq!(kept_fns(&graph, lm).len(), all);
}

/// The prelude as the entry keeps every bodied native method, so `chezzi check std/prelude.chz`
/// reads them all.
#[test]
fn a_prelude_entry_keeps_every_native_body() {
    let path = crate::resolver::std_root().join("prelude.chz");
    let graph = crate::resolver::build_graph(&path).expect("graph should build");
    let prelude = module(&graph, &["std", "prelude"]);
    let skips = graph.native_body_skips(prelude);
    for name in ["unwrap", "title", "sorted"] {
        assert!(!skips.skips(name), "{name} is skipped");
    }
}

/// A std body a program does not reach is no longer checked in that program, so each std file is
/// checked as an entry here: every body of every std file passes the checker.
#[test]
fn every_std_file_checks_clean_as_the_entry() {
    for (rel, _) in crate::native::std_embed::STD_FILES {
        let path = crate::resolver::std_root().join(rel);
        let graph = crate::resolver::build_graph(&path)
            .unwrap_or_else(|e| panic!("{}: {}", path.display(), e.message));
        let (res, _) = crate::checker::check_graph_diags(&graph, None);
        if let Err(errs) = res {
            panic!(
                "{}: {:?}",
                path.display(),
                errs.iter().map(|e| &e.message).collect::<Vec<_>>()
            );
        }
    }
}

/// A range literal counts only in a body the program reaches: `split_at` slices with `b[0..i]`,
/// `join` builds no range.
#[test]
fn a_range_in_a_skipped_std_body_records_no_range_use() {
    let skipped = graph_of("import std.binary as b\nprint(b.join([], b\"\"))\n");
    assert!(
        !skipped.prelude_used.uses(crate::resolver::RANGE_STRUCT),
        "a skipped body recorded a Range use"
    );
    let reached = graph_of("import std.binary as b\nprint(b.split_at(b\"ab\", 1))\n");
    assert!(
        reached.prelude_used.uses(crate::resolver::RANGE_STRUCT),
        "a reached body recorded no Range use"
    );
    compile_graph(&reached).expect("compile");
}

/// The prelude's bodied native methods (`int.from`, `Option.unwrap`) are checked and compiled
/// each only for a graph whose sources name it ([`crate::resolver::ModuleGraph::native_body_skips`]):
/// `print(1)` skips them, a member path (`int.from`, `T.from`) keeps them, and the kept program runs
/// them (`tests/chz/spec/builtin_from_test.chz`).
#[test]
fn prelude_native_bodies_are_kept_only_when_named() {
    const WATCHED: [&str; 6] = ["from", "try_from", "unwrap", "title", "is_cased", "sorted"];
    let rows: [(&str, &[&str]); 16] = [
        ("print(1)\n", &[]),
        // A carrier's force methods are bodied prelude methods too.
        ("x: int? = ?1\nprint(x.unwrap())\n", &["unwrap"]),
        ("x: int? = ?1\nprint(x ?? 0)\n", &[]),
        // `from` the import keyword and `bytes.from_iter` name no bodied method.
        ("import join from std.binary\nprint(join([], b\"\"))\n", &[]),
        ("print(bytes.from_iter([1]))\n", &[]),
        ("print(int.from(true))\n", &["from"]),
        ("print(float.try_from(\"1.5\") ?? 0.0)\n", &["try_from"]),
        // One name keeps one body, and the prelude body that it calls.
        ("print([2, 1].sorted())\n", &["sorted"]),
        ("print(\"ab\".title())\n", &["title", "is_cased"]),
        // The decision reads tokens: a comment between `.` and the name, or holding the path.
        ("x := (int.  # pick\n    from(true))\nprint(x)\n", &["from"]),
        (
            "f := (float.  # c\n    try_from)\nprint(f(\"2.5\") ?? 0.0)\n",
            &["try_from"],
        ),
        ("# int.from(true)\nprint(\"a.from\")\n", &[]),
        // `x.into[T]()` runs the target's `from`, which no source spells.
        ("print(true.into[int]())\n", &["from"]),
        ("print((3).into[float]())\n", &["from"]),
        ("print(\"5\".try_into[int]() ?? 0)\n", &["try_from"]),
        (
            "import From from std.convert\nfn lift[T: From[bool]](b: bool) -> T {\n    return T.from(b)\n}\nprint(lift[int](true))\n",
            &["from"],
        ),
    ];
    for (src, kept) in rows {
        let graph = graph_of(src);
        let skips = graph.native_body_skips(module(&graph, &["std", "prelude"]));
        for name in WATCHED {
            let want = kept.contains(&name);
            assert_eq!(!skips.skips(name), want, "{src:?}: kept the body of {name}");
        }
        let (res, _) = crate::checker::check_graph_diags(&graph, None);
        assert!(res.is_ok(), "{src:?}: {res:?}");
        let program = compile_graph(&graph).expect("compile");
        let from = program
            .native_methods
            .get("int")
            .is_some_and(|m| m.contains_key("from"));
        assert_eq!(from, kept.contains(&"from"), "{src:?}: compiled int.from");
    }
}

/// A derived conversion to a builtin lowers as the direct call does: to the native method that the
/// prelude body only forwards to, with no `CallStatic` frame. Each program is its own graph, so a
/// skipped prelude body would show here.
#[test]
fn a_derived_builtin_conversion_is_the_native_op() {
    for (src, native) in [
        ("print((3).into[float]())\n", "_to_float"),
        ("print(\"5\".try_into[int]() ?? 0)\n", "_to_int"),
        ("n: int! = (3.9).try_into()\nprint(n)\n", "_to_int"),
    ] {
        let program = compile_graph(&graph_of(src)).expect("compile");
        // The prelude has a toplevel too: the entry's is the last one.
        let entry = program.protos.iter().rfind(|p| p.name == "<toplevel>");
        let code = &entry.expect("toplevel proto").code;
        let native = crate::base::method_table::MethodNames::with_std().get(native);
        let calls = code
            .iter()
            .any(|op| matches!(op, Op::CallMethod { method, .. } if Some(*method) == native));
        let framed = code.iter().any(|op| matches!(op, Op::CallStatic { .. }));
        assert!(calls && !framed, "{src:?}: {code:?}");
    }
}
