//! What an `!x` tells the VM to do with the origin of its payload ([`Origin`]).

use super::*;
use crate::base::op::{Op, Origin};

/// Only a `str` that other code can hold is copied, and a conversion to the error type is no literal.
#[test]
fn a_raise_copies_only_a_shared_str() {
    let cases = [
        ("!\"bad\"", "int!", Origin::None),
        ("!r\"bad\"", "int!", Origin::None),
        ("!\"bad {i}\"", "int!", Origin::Own),
        ("!\"{MSG}\"", "int!", Origin::Own),
        ("!MSG", "int!", Origin::Shared),
        ("!MSG[0]", "int!", Origin::Shared),
        ("!(\"a\" + \"b\")", "int!", Origin::Shared),
        ("!(if i > 0: MSG else: \"b {i}\")", "int!", Origin::Shared),
        ("!Mine(\"x\")", "int!Mine", Origin::Shared),
    ];
    for (raise, ret, want) in cases {
        let src = format!(
            "MSG := \"m\"\nstruct Mine(Error) {{\n    s: str\n    fn error(self) -> str {{\n        return self.s\n    }}\n}}\n\
             fn f(i: int) -> {ret} {{\n    return {raise}\n}}\n"
        );
        let prog = compile_source(&src).unwrap_or_else(|e| panic!("{raise}: {e:?}"));
        let f = prog.protos.iter().find(|p| p.name == "f").expect("f");
        let got: Vec<Origin> = (f.code.iter())
            .filter_map(|op| match op {
                Op::NewEnum { origin, .. } => Some(*origin),
                _ => None,
            })
            .collect();
        assert_eq!(got, [want], "{raise}");
    }
}
