//! A failed `assert` in a program that came as tokens, with no source text. Every other text is in
//! `tests/chz/spec/assert_shows_values_test.chz`.

use super::*;

#[test]
fn without_source_text_only_values_are_shown() {
    let cases = [
        ("assert false\n", "assertion failed"),
        ("assert false, \"why\"\n", "assertion failed: why"),
        ("assert 1 == 2\n", "assertion failed: 1 == 2"),
        ("assert 3 in [4]\n", "assertion failed: 3 in [4]"),
        (
            "assert [4].contains(3)\n",
            "assertion failed: [4].contains(3)",
        ),
        ("assert false and 1 == 1\n", "assertion failed"),
        ("assert false or 1 == 2\n", "assertion failed: … or 1 == 2"),
    ];
    for (src, expect) in cases {
        let tokens = crate::lexer::tokenize(src).expect("lex");
        let mut module = crate::parser::parse(tokens).expect("parse");
        crate::desugar::run_standalone(&mut module).expect("desugar");
        let program = crate::compiler::compile_module_standalone(&module).expect("compile");
        let mut vm = Vm::new(Arc::new(program));
        let fault = vm.run().expect_err("the assert fails");
        assert_eq!(fault.message, expect, "src: {src}");
        assert!(fault.is_assert, "src: {src}");
    }
}
