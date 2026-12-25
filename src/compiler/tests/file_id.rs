//! A1 — `ModuleProto` carries the module's [`crate::lexer::Span::file`] id, so a compiled `Program`
//! can map a span back to the file it came from (`Program::file_path`). Nothing observable changes
//! yet; these are the plumbing tests later tasks build on.

use super::*;

use crate::test_support::TmpDir;

/// Entry imports TWO modules (`a`, `b`) that each import a further module (`c`, `d`) — so the
/// resolver's DFS pre-order `file` id assignment (parent parses before its imports recurse,
/// `resolver::mod.rs`) genuinely disagrees with `graph.modules`' deps-first post-order (a child
/// is PUSHED to the order vec only after it returns, i.e. before its importer). A `modules[file -
/// 1]` indexing bug would silently pick the wrong module here.
fn build_diamond() -> crate::resolver::ModuleGraph {
    let t = TmpDir::new();
    t.write("chezzi.toml", "[project]\nname = \"g\"\n");
    t.write("c.chz", "fn fc() -> int {\n    return 1\n}\n");
    t.write(
        "a.chz",
        "import c\nfn fa() -> int {\n    return c.fc() + 1\n}\n",
    );
    t.write("d.chz", "fn fd() -> int {\n    return 1\n}\n");
    t.write(
        "b.chz",
        "import d\nfn fb() -> int {\n    return d.fd() + 1\n}\n",
    );
    let entry = t.write(
        "main.chz",
        "import a\nimport b\nfn main() {\n    print(a.fa() + b.fb())\n}\nmain()\n",
    );
    // `t` (and its files) must outlive the graph build, but the graph itself holds no file
    // handles — dropping `t` after `build_graph` returns is fine, same as the resolver's own
    // fixture tests.
    crate::resolver::build_graph(&entry).expect("graph should build")
}

/// TICKET-255 — a program that holds no range value must not compile the prelude's `Range`
/// methods. Every `chezzi run` pays for each proto compiled before the first user statement.
#[test]
fn program_without_a_range_compiles_no_prelude_fn_protos() {
    let t = TmpDir::new();
    t.write("chezzi.toml", "[project]\nname = \"g\"\n");
    let entry = t.write("main.chz", "print(1)\n");
    let graph = crate::resolver::build_graph(&entry).expect("graph should build");
    let program = compile_graph(&graph).expect("compile");
    let range_protos: Vec<&str> = program
        .protos
        .iter()
        .map(|p| p.name.as_str())
        .filter(|n| !n.starts_with('<'))
        .collect();
    // No prelude fn proto and no protocol default: `Error.origin` is compiled only when a source
    // spells `.origin` (plan 2 Task 5 tree-shakes an unreached default).
    assert!(
        range_protos.is_empty(),
        "print(1) compiled prelude fn protos: {range_protos:?}"
    );
}

/// TICKET-255 — programs that build no `Range` value: a counting loop over a literal range takes the
/// counter path (`ast::counting_range`) and needs no struct.
const LAZY_ROWS: &[&str] = &[
    "print(1)\n",
    "for i in 0..3 {\n    print(i)\n}\n",
    "for i in 0..=3 {\n    print(i)\n}\n",
    "for i in 2.. {\n    break\n}\n",
    "for _ in 0..3 {\n    print(1)\n}\n",
    "n := 3\nwhile n > 0 {\n    for i in 0..n {\n        print(i)\n    }\n    n -= 1\n}\n",
];

/// TICKET-255 — programs that build a `Range` value: every one needs the prelude methods.
const RANGE_ROWS: &[&str] = &[
    "r := 0..3\nprint(r.len())\n",
    "xs := [1, 2, 3]\nprint(xs[0..2])\n",
    "print((0..3).len())\n",
    "print(\"{(0..3).len()}\")\n",
];

/// TICKET-255 — forms the walker may count either way; each must still compile.
const EITHER_ROWS: &[&str] = &[
    "print([x for x in 0..3])\n",
    "for i in (0..3) {\n    print(i)\n}\n",
];

fn graph_of(src: &str) -> crate::resolver::ModuleGraph {
    let t = TmpDir::new();
    t.write("chezzi.toml", "[project]\nname = \"g\"\n");
    let entry = t.write("main.chz", src);
    crate::resolver::build_graph(&entry).expect("graph should build")
}

fn prelude_range_methods(graph: &crate::resolver::ModuleGraph) -> Vec<String> {
    graph.modules[0]
        .ast
        .stmts
        .iter()
        .find_map(|s| match &s.kind {
            StmtKind::Struct { name, methods, .. } if name == crate::resolver::RANGE_STRUCT => {
                Some(methods.iter().map(|m| m.name.clone()).collect())
            }
            _ => None,
        })
        .expect("the prelude declares Range")
}

#[test]
fn range_free_graph_checks_no_prelude_fn_bodies() {
    for src in LAZY_ROWS {
        let graph = graph_of(src);
        assert!(
            !graph.prelude_used.uses(crate::resolver::RANGE_STRUCT),
            "{src:?} recorded a Range use"
        );
        // No protocol default body either: `Error.origin` is checked only when a source spells
        // `.origin`. No `Range` body is checked.
        let bodies = crate::checker::check_graph_counting_fn_bodies(&graph);
        assert_eq!(bodies, 0, "{src:?} checked {bodies} fn bodies");
    }
    for src in RANGE_ROWS {
        let graph = graph_of(src);
        assert!(
            graph.prelude_used.uses(crate::resolver::RANGE_STRUCT),
            "{src:?} recorded no Range use"
        );
        let bodies = crate::checker::check_graph_counting_fn_bodies(&graph);
        let methods = prelude_range_methods(&graph).len();
        assert!(
            bodies >= methods,
            "{src:?} checked {bodies} bodies, below {methods}"
        );
    }
}

#[test]
fn range_use_grid_matches_the_compiled_methods() {
    for src in LAZY_ROWS.iter().chain(RANGE_ROWS).chain(EITHER_ROWS) {
        let graph = graph_of(src);
        let program = compile_graph(&graph).unwrap_or_else(|e| panic!("{src:?}: {}", e.message));
        let have: Vec<&String> = program.structs[&program.range_key].methods.keys().collect();
        if LAZY_ROWS.contains(src) {
            assert!(have.is_empty(), "{src:?} compiled Range methods {have:?}");
        } else if RANGE_ROWS.contains(src) {
            for m in prelude_range_methods(&graph) {
                assert!(have.contains(&&m), "{src:?} lacks Range method {m}");
            }
        }
    }
}

/// The prelude's `RecvError` methods follow the same gate as `Range`'s: compiled only for a graph
/// whose non-prelude source holds a `recv` (a `.recv()` call or a `wait` recv arm) or names the
/// struct.
#[test]
fn recv_error_methods_are_compiled_only_for_a_graph_that_receives() {
    let rows: &[(&str, bool)] = &[
        (
            "print(1)
",
            false,
        ),
        (
            "c := Channel[int](1)
c.send(1)
print(c.try_send(2))
",
            false,
        ),
        (
            "c := Channel[int](1)
c.send(1)
print(c.recv())
",
            true,
        ),
        (
            "c := Channel[int](1)
c.send(1)
wait {
    v := c.recv() {
        print(v)
    }
}
",
            true,
        ),
        (
            "e := RecvError()
print(e.error())
",
            true,
        ),
    ];
    for (src, used) in rows {
        let graph = graph_of(src);
        let program = compile_graph(&graph).unwrap_or_else(|e| panic!("{src:?}: {}", e.message));
        let has = program.structs[&program.recv_error_key]
            .methods
            .contains_key("error");
        assert_eq!(has, *used, "{src:?} compiled RecvError.error: {has}");
    }
}

/// `TrySendError.error` follows the same gate: compiled only for a graph whose non-prelude source
/// holds a `try_send` or names the enum.
#[test]
fn try_send_error_methods_are_compiled_only_for_a_graph_that_uses_them() {
    let rows: &[(&str, bool)] = &[
        ("c := Channel[int](1)\nc.send(1)\n", false),
        ("c := Channel[int](1)\nprint(c.try_send(1))\n", true),
        ("print(TrySendError.Full.error())\n", true),
    ];
    for (src, used) in rows {
        let graph = graph_of(src);
        let program = compile_graph(&graph).unwrap_or_else(|e| panic!("{src:?}: {}", e.message));
        let key = crate::resolver::prelude_type_key(&graph, crate::resolver::TRY_SEND_ERROR_ENUM);
        let has = program.enum_methods[&key].contains_key("error");
        assert_eq!(has, *used, "{src:?} compiled TrySendError.error: {has}");
    }
}

#[test]
fn module_protos_carry_their_graph_file_ids() {
    let graph = build_diamond();
    assert!(graph.modules.len() >= 5, "expected the 5 written modules");
    let program = compile_graph(&graph).expect("compile");
    assert_eq!(program.modules.len(), graph.modules.len());

    let mut seen = std::collections::HashSet::new();
    for (i, lm) in graph.modules.iter().enumerate() {
        assert_eq!(
            program.modules[i].file,
            lm.file,
            "module {} (index {i}) lost its graph file id",
            lm.label()
        );
        assert_ne!(lm.file, 0, "module {} got sentinel file id 0", lm.label());
        assert!(
            seen.insert(lm.file),
            "file id {} is not unique across modules",
            lm.file
        );
    }
}

#[test]
fn file_path_resolves_by_id_not_by_index() {
    let graph = build_diamond();
    let program = compile_graph(&graph).expect("compile");

    for lm in &graph.modules {
        assert_eq!(
            program.file_path(lm.file),
            Some(lm.id.0.as_path()),
            "file_path({}) should resolve to {}'s path — a `modules[file - 1]` index bug \
                 returns some OTHER module's path here (pre-order file ids vs. post-order modules)",
            lm.file,
            lm.label()
        );
    }
    assert_eq!(program.file_path(0), None, "file id 0 must never resolve");
    assert_eq!(
        program.file_path(99999),
        None,
        "an unknown file id must resolve to None, not panic"
    );
}

#[test]
fn single_module_compile_has_no_file_id() {
    let tokens = crate::lexer::tokenize("fn main() {\n    print(1)\n}\nmain()\n").expect("lex");
    let module = crate::parser::parse(tokens).expect("parse");
    let program = compile_module_standalone(&module).expect("compile");

    // The prelude, then the entry.
    assert_eq!(program.modules.len(), 2);
    assert_eq!(program.modules[1].file, 0);
    assert_eq!(program.file_path(0), None);
}
