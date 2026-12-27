//! TICKET-300 (SC-6): a one-arg bracketed call `head[k](args)` has two readings (DEC-210). The
//! checker records which one it took on the CALL node, for both outcomes; the compiler reads it
//! and never guesses.
use super::*;

/// The `Debug` of every resolution the checker recorded for `src`'s module, one per line.
fn recorded(src: &str) -> Vec<String> {
    let tokens = crate::lexer::tokenize(src).expect("lex");
    let mut module = crate::parser::parse(tokens).expect("parse");
    crate::desugar::run_standalone(&mut module).expect("desugar");
    let graph = crate::resolver::standalone_graph(&module.stmts);
    let (_, tables) = crate::checker::resolve_compile_tables(&graph);
    let (_, _, _, _, _, _, rs, _, _, _, _, _, _, _, _) = tables;
    rs.values().map(|r| format!("{r:?}")).collect()
}

fn count(rs: &[String], name: &str) -> usize {
    rs.iter().filter(|r| r.as_str() == name).count()
}

#[test]
fn a_type_args_bracket_call_records_its_reading() {
    let rs = recorded(
        "fn id[T](x: T) -> T {\n    return x\n}\nfn main() {\n    y := id[int](1)\n    print(y)\n}\n",
    );
    assert_eq!(count(&rs, "TypeArgsCall"), 1, "reading counts");
    assert_eq!(count(&rs, "IndexCall"), 0, "reading counts");
}

#[test]
fn an_index_bracket_call_records_its_reading() {
    let rs = recorded(
        "fn one(x: int) -> int {\n    return x\n}\nfn main() {\n    fs := [one]\n    k := 0\n    print(fs[k](1))\n}\n",
    );
    assert_eq!(count(&rs, "IndexCall"), 1, "reading counts");
    assert_eq!(count(&rs, "TypeArgsCall"), 0, "reading counts");
}

/// Parse, desugar and compile `src` (the production lowering of one module).
fn compiles(src: &str) -> Result<(), String> {
    let tokens = crate::lexer::tokenize(src).expect("lex");
    let mut module = crate::parser::parse(tokens).expect("parse");
    crate::desugar::run_standalone(&mut module).expect("desugar");
    compile_module_standalone(&module)
        .map(|_| ())
        .map_err(|e| e.message)
}

#[test]
fn a_type_args_bracket_call_compiles() {
    let src = "fn id[T](x: T) -> T {\n    return x\n}\nfn main() {\n    y := id[int](1)\n    print(y)\n}\nmain()\n";
    assert_eq!(compiles(src), Ok(()));
}

#[test]
fn an_index_bracket_call_compiles() {
    let src = "fn one(x: int) -> int {\n    return x\n}\nfn main() {\n    fs := [one]\n    k := 0\n    print(fs[k](1))\n}\nmain()\n";
    assert_eq!(compiles(src), Ok(()));
}
