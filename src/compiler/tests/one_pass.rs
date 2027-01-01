//! One checker pass gives the diagnostics and the compiler's tables (`checker::check_for_compile`).
//! `chezzi run` compiles from that pass; a caller that did not check gets the tables of
//! [`crate::checker::resolve_compile_tables`]. Both must give one program.

use super::*;

/// The parts of `p` that the run reads by index. A `HashMap` prints in no fixed order, so none is here.
fn shape(p: &Program) -> [String; 4] {
    [
        format!("{:#?}", p.protos),
        format!("{:#?}", p.modules),
        format!("{:#?}", p.literals),
        format!("{:#?} {:?}", p.cffi_defs, p.proto_home),
    ]
}

/// Compile the checked `graph` from the tables of its check, and again from the tables pass of
/// `compile_graph`: what differs, or nothing.
fn differs(graph: &crate::resolver::ModuleGraph) -> Option<&'static str> {
    let (tables, warnings) = crate::checker::check_for_compile(graph, None);
    let (res, plain_warnings) = crate::checker::check_graph_diags(graph, None);
    if warnings != plain_warnings {
        return Some("warnings");
    }
    let tables = match (tables, res) {
        (Ok(tables), Ok(())) => tables,
        (Err(a), Err(b)) if a == b => return None,
        _ => return Some("errors"),
    };
    let one = compile_graph_with(graph, tables).map(|p| shape(&p));
    let two = compile_graph(graph).map(|p| shape(&p));
    match (one, two) {
        (Ok(a), Ok(b)) => ["protos", "modules", "literals", "cffi"]
            .into_iter()
            .zip(a.iter().zip(&b))
            .find_map(|(what, (a, b))| (a != b).then_some(what)),
        (Err(a), Err(b)) if a.message == b.message && a.span == b.span => None,
        _ => Some("compile result"),
    }
}

#[test]
fn every_shipped_program_compiles_the_same_from_the_tables_of_its_check() {
    let entries =
        crate::native::std_embed::example_programs(&crate::native::std_embed::checkout_root());
    assert!(entries.len() > 100, "found {} programs", entries.len());
    let bad: Vec<String> = entries
        .iter()
        .filter_map(|path| {
            let graph = crate::resolver::build_graph(path).expect("graph");
            differs(&graph).map(|what| format!("{}: {what}", path.display()))
        })
        .collect();
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// The tables belong to one graph: programs that are checked one after the other, each with its own
/// witness, keyword and extern entries, and compiled in the other order, each get their own.
#[test]
fn two_programs_of_one_process_keep_their_own_tables() {
    let sources = [
        "protocol Make {\n    fn make() -> Self\n}\nstruct A(Make) {\n    n: int\n    fn make() -> Self {\n        return A(1)\n    }\n}\nfn new[T: Make]() -> T {\n    return T.make()\n}\na: A = new()\nprint(a.n)\n",
        "fn greet(name: str, punct: str) -> str {\n    return name + punct\n}\ng := greet\nprint(g(punct = \"!\", name = \"Bob\"))\n",
        "import int32 from std.ffi\nextern \"c\" {\n    fn abs(x: int32) -> int32\n}\nprint(abs(-3))\n",
    ];
    let graphs = sources.map(|src| {
        let t = crate::test_support::TmpDir::new();
        let entry = t.write("main.chz", src);
        crate::resolver::build_graph(&entry).expect("graph")
    });
    let tables = graphs.each_ref().map(|g| {
        crate::checker::check_for_compile(g, None)
            .0
            .unwrap_or_else(|e| panic!("{e:?}"))
    });
    for (graph, tables) in graphs.iter().zip(tables).rev() {
        let one = compile_graph_with(graph, tables).expect("compile");
        let two = compile_graph(graph).expect("compile");
        assert_eq!(shape(&one), shape(&two));
    }
}

/// A program with an error gives no tables, and the error is the type error, also when the pass
/// recorded an extern with a struct that holds itself.
#[test]
fn a_program_with_an_error_gives_its_errors_and_no_tables() {
    let t = crate::test_support::TmpDir::new();
    let entry = t.write(
        "main.chz",
        "import int32 from std.ffi\nstruct P {\n    x: int32\n    p: P\n}\nextern \"c\" {\n    fn f(p: P) -> P\n}\nn: int = \"a\"\n",
    );
    let graph = crate::resolver::build_graph(&entry).expect("graph");
    let (tables, _) = crate::checker::check_for_compile(&graph, None);
    let errors = tables.err().expect("the program has a type error");
    assert!(
        errors.iter().any(|e| e.message.contains("str")),
        "no type error of `n`: {errors:?}"
    );
    assert_eq!(
        Err(errors),
        crate::checker::check_graph_diags(&graph, None).0
    );
}
