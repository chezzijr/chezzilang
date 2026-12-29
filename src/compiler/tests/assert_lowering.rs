//! The bytecode of a passing `assert`: it leaves nothing on the stack (no growth per execution) and
//! does no work for the text beyond a store for each value that cannot be read again.

use super::*;
use crate::base::op::Op;

fn compile(src: &str) -> crate::base::op::Program {
    let tokens = crate::lexer::tokenize(src).expect("lex");
    let mut module = crate::parser::parse(tokens).expect("parse");
    crate::desugar::run_standalone(&mut module).expect("desugar");
    compile_module_standalone(&module).expect("compile")
}

/// The entry's toplevel: the last one, after the prelude's.
fn toplevel(p: &crate::base::op::Program) -> &crate::base::op::Proto {
    p.protos
        .iter()
        .rfind(|q| q.name == "<toplevel>")
        .expect("toplevel proto")
}

/// The ops of the `assert` that ends `src`, up to the end of its passing path: the `Jump` over the
/// failing one, right after the last test, so that no operand is left on the stack.
fn passing_path(src: &str) -> Vec<Op> {
    let prog = compile(src);
    let code = &toplevel(&prog).code;
    let end = code
        .windows(2)
        .position(|w| matches!(w, [Op::JumpIfFalse(_), Op::Jump(_)]))
        .unwrap_or_else(|| panic!("no passing path in {code:?}"));
    code[..end + 2].to_vec()
}

fn stores(path: &[Op]) -> usize {
    path.iter()
        .filter(|op| matches!(op, Op::SetLocal(_)))
        .count()
}

#[test]
fn passing_comparison_assert_leaves_no_operand() {
    let path = passing_path("i := 0\nassert i < 3\n");
    // `i` is a global, which a call in the condition could change.
    assert_eq!(stores(&path), 1, "{path:?}");
}

#[test]
fn a_literal_operand_is_not_stored() {
    let path = passing_path("assert 1 < 3 and \"a\" in \"abc\"\n");
    assert_eq!(stores(&path), 0, "{path:?}");
}

#[test]
fn non_comparison_assert_keeps_the_jump_adjacent() {
    let path = passing_path("assert 4 in [1, 2, 3]\n");
    assert_eq!(stores(&path), 1, "{path:?}");
}

#[test]
fn a_long_chain_has_code_that_grows_with_its_length() {
    for op in ["and", "or"] {
        let sides = vec!["[1].contains(1)"; 400].join(&format!(" {op} "));
        let src = format!("assert {sides}\n");
        let prog = crate::on_frontend_stack(move || compile(&src));
        let len = toplevel(&prog).code.len();
        assert!(len < 20 * 400, "{op}: {len} ops");
    }
}
