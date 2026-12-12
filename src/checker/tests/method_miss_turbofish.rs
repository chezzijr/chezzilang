//! A member-level turbofish on a method that DOES NOT EXIST must report the missing method, not
//! a turbofish arity error. `s.into[int]()` used to say "method 'into' takes no type argument(s)
//! (it declares no own type parameters)" even though `str` has no `into` at all.
//!
//! One grid over receiver kinds whose method table is authoritative: a scalar, a user struct, a
//! user enum and a module. Reserved builtin receivers (`List`, `RwShared`, …) keep the old arity
//! answer: their arm dispatchers serve methods (`iter`, `len`, `contains`) that have no table row,
//! so a table miss cannot mean "absent" there.

use super::*;

#[test]
fn a_missing_method_with_a_turbofish_reports_the_missing_method() {
    // Builtin scalar: the AoC discovery. `str` has no `into`; the parse is `to_int`.
    rejects(
        "fn main():\n    print(\"x\".into[int]())\nmain()\n",
        "type str has no method 'into'",
    );
    // User struct.
    rejects(
        "struct P:\n    x: int\nfn main():\n    print(P(1).nope[int]())\nmain()\n",
        "type P has no method 'nope'",
    );
    // User enum.
    rejects(
        "enum E:\n    A\nfn main():\n    print(E.A.nope[int]())\nmain()\n",
        "type E has no method 'nope'",
    );
    // Module member.
    rejects(
        "import std.math\nfn main():\n    print(math.nope[int]())\nmain()\n",
        "module 'math' has no member 'nope'",
    );
}

#[test]
fn an_existing_non_generic_method_still_rejects_a_turbofish_as_an_arity_error() {
    rejects(
        "fn main():\n    print([1].len[int]())\nmain()\n",
        "takes no type argument(s)",
    );
    rejects(
        "fn main():\n    print(\"x\".upper[int]())\nmain()\n",
        "takes no type argument(s)",
    );
}

#[test]
fn an_existing_generic_method_still_accepts_its_turbofish() {
    ok("fn main():\n    print([1].map[int](fn(x): x))\nmain()\n");
}
