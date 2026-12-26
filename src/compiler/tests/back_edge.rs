//! Cancellation points: a cancel is delivered at loop BACK-EDGES (plus blocking ops), so a hot
//! loop stays cancellable (`Vm::jump_checked`, src/vm/exec.rs). That rests on every loop form
//! lowering to a BACKWARD `Op::Jump` — pin it here so a future peephole pass cannot thread the
//! back-edge out of existence and silently make hot loops uncancellable.
use super::*;
use crate::base::op::Op;

fn has_back_edge(src: &str) -> bool {
    let tokens = crate::lexer::tokenize(src).expect("lex");
    let module = crate::parser::parse(tokens).expect("parse");
    let prog = compile_module_standalone(&module).expect("compile");
    prog.protos.iter().any(|p| {
        p.code
            .iter()
            .enumerate()
            .any(|(k, op)| matches!(op, Op::Jump(t) if *t <= k))
    })
}

#[test]
fn loop_back_edge_is_a_backward_jump() {
    assert!(
        has_back_edge(
            "fn f() {\n    i := 0\n    while i < 3 {\n        i = i + 1\n    }\n}\nf()\n"
        ),
        "`while` must lower to a backward Op::Jump (the cancellation checkpoint)"
    );
    assert!(
        has_back_edge("fn f() {\n    for x in [1, 2] {\n        print(x)\n    }\n}\nf()\n"),
        "`for` must lower to a backward Op::Jump (the cancellation checkpoint)"
    );
}

/// The ops of `f` for a `for` over `decl`, by name.
fn for_ops(decl: &str, iter: &str) -> Vec<String> {
    let src =
        format!("{decl}\nfn f() {{\n    for x in {iter} {{\n        print(x)\n    }}\n}}\nf()\n");
    let tokens = crate::lexer::tokenize(&src).expect("lex");
    let module = crate::parser::parse(tokens).expect("parse");
    let prog = compile_module_standalone(&module).expect("compile");
    let f = prog
        .protos
        .iter()
        .find(|p| p.name == "f")
        .expect("the fn f");
    f.code
        .iter()
        .map(|op| {
            let text = format!("{op:?}");
            text.split([' ', '(']).next().expect("a name").to_string()
        })
        .collect()
}

/// A `for` has one path: the ops do not depend on what it walks.
#[test]
fn a_for_loop_has_one_path() {
    let list = for_ops("xs := [1, 2]", "xs");
    assert_eq!(list, for_ops("xs := Channel[int](2)", "xs"));
    assert_eq!(
        list,
        for_ops(
            "struct C {\n    n: int\n    fn next(self) -> int? {\n        return None\n    }\n}\nxs := C(1)",
            "xs"
        )
    );
    assert_eq!(
        list,
        [
            "GetGlobalSlot",
            "IterInit",
            "SetLocal",
            "IterNext",
            "SetLocal",
            "GetLocal",
            "CallPrint",
            "Pop",
            "Jump",
            "Nil",
            "Return"
        ]
    );
}
