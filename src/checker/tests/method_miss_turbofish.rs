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
    // Builtin scalar: the AoC discovery. A str converts to an int only by `try_into`.
    rejects(
        "fn main() {\n    print(\"x\".into[int]())\n}\nmain()\n",
        "type str has no into for int: the conversion can fail, so write `.try_into[int]()`",
    );
    // User struct.
    rejects(
        "struct P {\n    x: int\n}\nfn main() {\n    print(P(1).nope[int]())\n}\nmain()\n",
        "type P has no method 'nope'",
    );
    // User enum.
    rejects(
        "enum E {\n    A\n}\nfn main() {\n    print(E.A.nope[int]())\n}\nmain()\n",
        "type E has no method 'nope'",
    );
    // Module member.
    rejects(
        "import std.math\nfn main() {\n    print(math.nope[int]())\n}\nmain()\n",
        "module 'math' has no member 'nope'",
    );
}

#[test]
fn an_existing_non_generic_method_still_rejects_a_turbofish_as_an_arity_error() {
    rejects(
        "fn main() {\n    print([1].len[int]())\n}\nmain()\n",
        "takes no type argument(s)",
    );
    rejects(
        "fn main() {\n    print(\"x\".upper[int]())\n}\nmain()\n",
        "takes no type argument(s)",
    );
}

#[test]
fn an_existing_generic_method_still_accepts_its_turbofish() {
    ok("fn main() {\n    print([1].map[int](fn(x): x))\n}\nmain()\n");
}

/// The force methods belong to the carriers (`T?`, `T!E`): the method miss, the argument count and the
/// turbofish answers come from the ordinary enum-method path, and the old prelude functions are gone.
#[test]
fn carrier_force_methods_use_the_enum_method_diagnostics() {
    for recv in ["x: int? = ?1\n", "x := \"1\".try_into[int]()\n"] {
        ok(&format!(
            "{recv}print(x.unwrap())\nprint(x.expect(\"m\"))\nprint(x.expect(msg=\"m\"))\n"
        ));
        rejects(
            &format!("{recv}print(x.unwrp())\n"),
            "has no method 'unwrp'",
        );
        rejects(
            &format!("{recv}print(x.nope[int]())\n"),
            "has no method 'nope'",
        );
        rejects(
            &format!("{recv}print(x.unwrap[int]())\n"),
            "takes no type argument(s)",
        );
        rejects(&format!("{recv}print(x.expect())\n"), "expect");
        rejects(
            &format!("{recv}print(x.expect(1))\n"),
            "expected str, found int",
        );
    }
    rejects("x: int? = ?1\nprint(unwrap(x))\n", "unknown name 'unwrap'");
    rejects(
        "print(expect(\"1\".try_into[int](), \"m\"))\n",
        "unknown name 'expect'",
    );
}
