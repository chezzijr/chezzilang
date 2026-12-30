//! TICKET-265: the std protocols live in their std modules. A bound `[T: Add]` needs
//! `import Add from std.ops`; `Any` and `Error` stay global; an operator needs no import.

use super::*;
use crate::ast::StmtKind;

/// `(name, owning module, type-parameter count)` of every std protocol, read from the `protocol`
/// declarations in `std/*.chz` (the one source), never from a list kept here. A `_` protocol is
/// private to its module: `std_internal_names_are_hidden_from_user_modules` has its cells.
fn std_protocols() -> Vec<(String, String, usize)> {
    graph_pass::std_protocol_decls()
        .iter()
        .filter(|p| !is_module_private(&p.name))
        .map(|p| {
            let StmtKind::Protocol { type_params, .. } = &p.stmt.kind else {
                panic!("std protocol '{}' is not a protocol statement", p.name);
            };
            (p.name.clone(), p.module.clone(), type_params.len())
        })
        .collect()
}

/// `P` for a plain protocol, `P[int, int]` for one with two type parameters.
fn spelled(name: &str, arity: usize) -> String {
    if arity == 0 {
        name.to_string()
    } else {
        format!("{name}[{}]", vec!["int"; arity].join(", "))
    }
}

/// The five positions the import gate changes, as `(label, program naming the protocol as X)`: a
/// bound, a where clause, an annotation, an alias body and an embed. `user_protocol_key` serves all.
fn positions(x: &str) -> [(&'static str, String); 5] {
    [
        ("p1 bound", format!("fn f[T: {x}](v: T) {{}}\n")),
        (
            "p2 where clause",
            format!("fn f[T](v: T) -> int where T: {x} {{\n    return 0\n}}\n"),
        ),
        (
            "p3 annotation",
            format!("fn g(v: {x}) -> int {{\n    return 0\n}}\n"),
        ),
        (
            "p4 alias body",
            format!("type Al = {x}\nfn g(v: Al) -> int {{\n    return 0\n}}\n"),
        ),
        (
            "p5 embed",
            format!("protocol P({x}) {{\n    fn m(self) -> int\n}}\n"),
        ),
    ]
}

/// The messages of `src` that say a name is unknown.
fn unknown_errors(src: &str) -> Vec<String> {
    check_src(src)
        .into_iter()
        .map(|e| e.message)
        .filter(|m| m.contains("unknown"))
        .collect()
}

/// Every std protocol x every position x {no import, from-import, aliased import, qualified}: with
/// no import the name is unknown; each import form makes it known. `Any` and `Error` (global) are
/// known with no import. The cells come from the `protocol` declarations in `std/*.chz`.
#[test]
fn std_protocol_import_grid() {
    let protocols = std_protocols();
    assert!(
        protocols.len() >= 25,
        "the grid reads {} protocols from std/*.chz",
        protocols.len()
    );
    let mut red: Vec<String> = Vec::new();
    for (name, module, arity) in protocols {
        let last = module.rsplit('.').next().unwrap_or(&module).to_string();
        let plain = positions(&spelled(&name, arity));
        let aliased = positions(&spelled("Alias", arity));
        let qualified = positions(&spelled(&format!("{last}.{name}"), arity));
        for (i, (label, body)) in plain.iter().enumerate() {
            let got = unknown_errors(body);
            if module == "std.prelude" {
                if !got.is_empty() {
                    red.push(format!("{label} {name}: global, got {got:?}"));
                }
                continue;
            }
            // (i) no import: the name is reported, and a bound also names the import.
            let errs = check_src(body);
            if !errs
                .iter()
                .any(|e| e.message.contains(&format!("'{name}'")))
            {
                red.push(format!("{label} {name}: no import checked, got {errs:?}"));
            }
            let want = format!("unknown name '{name}'");
            let hint = format!("import {name} from {module}");
            if i == 0
                && !errs
                    .iter()
                    .any(|e| e.message.contains(&want) && e.message.contains(&hint))
            {
                red.push(format!(
                    "{label} {name}: want `{want}` and `{hint}`, got {errs:?}"
                ));
            }
            // (ii) from-import, (iii) aliased import, (iv) qualified spelling after `import module`.
            let cells = [
                (
                    "from-import",
                    format!("import {name} from {module}\n{body}"),
                ),
                (
                    "aliased import",
                    format!("import {name} as Alias from {module}\n{}", aliased[i].1),
                ),
                ("qualified", format!("import {module}\n{}", qualified[i].1)),
            ];
            for (how, src) in cells {
                let got = unknown_errors(&src);
                if !got.is_empty() {
                    red.push(format!("{label} {name} {how}: {got:?}"));
                }
            }
        }
    }
    assert!(red.is_empty(), "red cells:\n{}", red.join("\n"));
}

/// One import binding licenses both meanings of `Iterator` (the value type and the bound), under
/// the imported name or an alias. Two bounds through different spellings are one `Iterator`
/// bound twice. An aliased non-`Iterator` protocol resolves through the same binding.
#[test]
fn iterator_alias_licenses_the_bound() {
    ok(
        "import Iterator as It from std.iter\nfn f[S: It[int]](s: S) {}\nfn gen() -> It[int] {\n    yield 1\n}\nprint(1)\n",
    );
    rejects(
        "import std.iter\nimport Iterator as It from std.iter\nfn f[S: It[int] + iter.Iterator[int]](s: S) {}\n",
        "'S' has more than one Iterator bound",
    );
    rejects(
        "import Iterator from std.iter\nimport Iterator as It from std.iter\nfn f[S: It[int] + Iterator[int]](s: S) {}\n",
        "'S' has more than one Iterator bound",
    );
    ok(
        "import Add as A from std.ops\nfn f[T: A](a: T, b: T) -> T {\n    return a + b\n}\nprint(f(1, 2))\n",
    );
}

/// Importing a protocol from a module that does not declare it is an error, in every cell.
#[test]
fn std_protocol_import_from_the_wrong_module_is_rejected() {
    for (name, module, _) in std_protocols() {
        if module == "std.prelude" {
            continue;
        }
        let wrong = if module == "std.cmp" {
            "std.ops"
        } else {
            "std.cmp"
        };
        let src = format!("import {name} from {wrong}\nprint(1)\n");
        let errs = check_src(&src);
        assert!(
            !errs.is_empty(),
            "`import {name} from {wrong}` checked, but {module} owns '{name}'"
        );
    }
}

/// `Iterator[T]` as a value type needs the import, like every std protocol.
#[test]
fn iterator_value_type_needs_import() {
    let body = "fn count(n: int) -> Iterator[int] {\n    i := 0\n    while i < n {\n        yield i\n        i += 1\n    }\n}\nprint([x for x in count(3)])\n";
    rejects(body, "unknown generic type 'Iterator'");
    ok(&format!("import Iterator from std.iter\n{body}"));
}

/// The qualified spelling `iter.Iterator[int]` is the generator type, like the bare spelling.
#[test]
fn qualified_iterator_is_the_generator_type() {
    ok(
        "import std.iter as iter\n\nfn count(n: int) -> iter.Iterator[int] {\n    i := 0\n    while i < n {\n        yield i\n        i += 1\n    }\n}\n\nprint([x for x in count(3)])\n",
    );
    ok(
        "import std.iter\n\nfn count(n: int) -> iter.Iterator[int] {\n    i := 0\n    while i < n {\n        yield i\n        i += 1\n    }\n}\n\nprint([x for x in count(3)])\n",
    );
}

/// The arity of a builtin type reached by qualified path comes from the type itself: a wrong count
/// is reported for `iter.Iterator` as it is for `concurrency.Shared`.
#[test]
fn qualified_builtin_type_arity_is_checked() {
    rejects(
        "import std.iter\nfn f(x: iter.Iterator[int, int]) -> int {\n    return 0\n}\n",
        "type 'iter.Iterator' expects 1 type argument(s), got 2",
    );
    rejects(
        "import std.concurrency\nfn f(x: concurrency.Shared[int, int]) -> int {\n    return 0\n}\n",
        "type 'concurrency.Shared' expects 1 type argument(s), got 2",
    );
    rejects(
        "import std.net\nfn f(x: net.Socket[int]) -> int {\n    return 0\n}\n",
        "type 'net.Socket' expects 0 type argument(s), got 1",
    );
}

/// A builtin type that is not a protocol keeps its import: `Socket` needs `import Socket from std.net`.
#[test]
fn non_protocol_builtin_type_still_needs_its_import() {
    rejects(
        "fn f(s: Socket) -> int {\n    return 1\n}\nprint(1)\n",
        "unknown type 'Socket'",
    );
}

/// Owner decision 2: `Hashable` embeds `Eq`, so a `[T: Hashable]` body may compare `T` and build a
/// `Set[T]`/`Map[T, _]` with no `Eq` bound, and a type with a `hash` whose `eq` cannot hold is not
/// `Hashable`.
#[test]
fn hashable_bound_licenses_eq() {
    ok(
        "import Hashable from std.cmp\nfn same[T: Hashable](a: T, b: T) -> bool {\n    return a == b\n}\nprint(same(1, 1))\n",
    );
    ok(
        "import Hashable from std.cmp\nfn uniq[T: Hashable](xs: List[T]) -> int {\n    return Set.from_iter(xs).len()\n}\nprint(uniq([1, 1, 2]))\n",
    );
    ok(
        "import Hashable from std.cmp\nfn tally[T: Hashable](x: T) -> int {\n    m := {x: 1}\n    return m.len()\n}\nprint(tally(\"a\"))\n",
    );
    // Must still fail: a bound-free `T` still cannot be compared or used as a key.
    rejects(
        "fn same[T](a: T, b: T) -> bool {\n    return a == b\n}\n",
        "T is not bounded by Eq",
    );
    rejects(
        "fn uniq[T](xs: List[T]) -> int {\n    return Set.from_iter(xs).len()\n}\n",
        "type T does not satisfy Hashable",
    );
    // Must still fail: `hash` alone does not make `Box[Tag]` a key when its `eq` needs `compare`.
    // The message names the `Eq` half, which is the half that fails.
    rejects(
        "import Comparable, Eq, Hashable from std.cmp\nstruct Tag {\n    n: int\n}\nstruct Box[T](Eq, Hashable) {\n    val: T\n    fn hash(self) -> int {\n        return 0\n    }\n    fn eq(self, other: Box[T]) -> bool where T: Comparable {\n        return self.val.compare(other.val) == 0\n    }\n}\nprint(Set.from_iter([Box(Tag(1))]).len())\n",
        "Box[Tag]'s `eq` requires Tag: Comparable",
    );
}

/// An operator or a hook needs no import: the protocol name appears nowhere in the program.
#[test]
fn operators_need_no_import() {
    ok(
        "a := 1 + 2\nb := 3 < 4\nc := \"x\" == \"y\"\nxs := [1, 2, 3]\nd := xs[0]\nxs[1] = 5\ne := 2 in xs\nfor v in xs {\n    print(v)\n}\nm := {1: 2}\nprint(a, b, c, d, e, \"{m}\", \"{xs}\")\n",
    );
    ok(
        "import Add from std.ops\nimport Stringable from std.string\nstruct P(Add, Stringable) {\n    n: int\n    fn add(self, other: P) -> P {\n        return P(self.n + other.n)\n    }\n    fn str(self) -> str {\n        return \"P\"\n    }\n}\nprint(P(1) + P(2))\n",
    );
}

/// `std_protocol_decls` reads the `protocol` statements the build script extracted from its parse
/// of each std file. It must equal what a full parse of every `STD_FILES` entry finds, spans
/// included: a std file's spans carry its id, `index + 1`.
#[test]
fn std_protocol_decls_equal_a_full_parse() {
    let mut full: Vec<(String, String, crate::ast::Stmt)> = Vec::new();
    for (index, (rel, src)) in crate::native::std_embed::STD_FILES.iter().enumerate() {
        let module = format!("std.{}", rel.trim_end_matches(".chz").replace('/', "."));
        let (ast, _) = crate::parser::parse_module_source(src, index as u32 + 1, &|_: &str| false)
            .expect("std parses");
        for s in &ast.stmts {
            if let StmtKind::Protocol { name, .. } = &s.kind {
                full.push((name.clone(), module.clone(), s.clone()));
            }
        }
    }
    let found: Vec<_> = graph_pass::std_protocol_decls()
        .iter()
        .map(|p| (p.name.clone(), p.module.clone(), p.stmt.clone()))
        .collect();
    assert_eq!(found, full);
}

/// `STD_STRUCTS` and `STD_ENUMS` name the types a full parse of every std file finds.
#[test]
fn std_type_names_equal_a_full_parse() {
    use crate::native::std_embed::{STD_ENUMS, STD_FILES, STD_STRUCTS};
    let (mut structs, mut enums) = (Vec::new(), Vec::new());
    for (index, (_, src)) in STD_FILES.iter().enumerate() {
        let (ast, _) = crate::parser::parse_module_source(src, index as u32 + 1, &|_: &str| false)
            .expect("std parses");
        for s in ast.stmts {
            if let StmtKind::Struct { name, .. } | StmtKind::NativeStruct { name, .. } = s.kind {
                structs.push(name);
            } else if let StmtKind::Enum { name, .. } | StmtKind::NativeEnum { name, .. } = s.kind {
                enums.push(name);
            }
        }
    }
    assert_eq!(STD_STRUCTS, structs);
    assert_eq!(STD_ENUMS, enums);
}

/// A signature error in a struct or enum method points into that method's line, not at the type's
/// header line.
#[test]
fn a_method_signature_error_points_at_the_method() {
    for (owner, head) in [
        ("struct", "struct S {\n    v: int\n"),
        ("enum", "enum E {\n    A\n"),
    ] {
        for (what, sig) in [
            ("bound", "fn m[T: Hashable](self, x: T) -> int"),
            ("param type", "fn m(self, x: Nope) -> int"),
        ] {
            let src = format!("{head}    {sig} {{\n        return 0\n    }}\n}}\nprint(1)\n");
            let errs = check_src(&src);
            assert_eq!(errs.len(), 1, "{owner} {what}: {errs:?}");
            assert_eq!(errs[0].span.line, 3, "{owner} {what}: {}", errs[0].message);
        }
    }
}

/// D48's sibling in the embed validator: a user protocol whose name matches a std one (`Schema`)
/// must still be validated by ITS OWN embeds. `validate_protocol_embeds` walked the shape fetched by
/// bare name, which maps a std name to the seeded std protocol (no embeds), so every embed rule was
/// silently skipped for the user's protocol.
#[test]
fn a_user_protocol_named_like_a_std_one_keeps_its_embed_rules() {
    let base = "protocol Base {\n    fn foo(self) -> int\n}\n";
    // (1) two embeds with the same method name and different signatures.
    rejects(
        &format!(
            "{base}protocol Other {{\n    fn foo(self) -> bool\n}}\n\
             protocol Schema(Base, Other) {{\n    fn bar(self) -> int\n}}\n\
             struct S(Schema) {{\n    fn foo(self) -> bool {{\n        return false\n    }}\n}}\n"
        ),
        "conflicting signature for method 'foo'",
    );
    // (2) a cyclic embed chain through the same-named protocol.
    rejects(
        "protocol Schema(Base) {\n    fn bar(self) -> int\n}\n\
         protocol Base(Schema) {\n    fn foo(self) -> int\n}\n",
        "cyclic protocol embedding involving 'Schema'",
    );
}

/// Every method of every std protocol: it is a hook exactly when the protocol is the one `HOOKS`
/// names for it. `std.codec`'s `Source.str` has a hook's name and is an ordinary method;
/// `Iterator.iter` is a default.
#[test]
fn a_std_requirement_is_a_hook_only_in_the_hooks_own_protocol() {
    use crate::base::hooks::{HOOKS, Hook};
    let c = prelude_container_checker();
    let mut hooks = 0;
    let mut namesakes = Vec::new();
    for p in graph_pass::std_protocol_decls() {
        let StmtKind::Protocol { methods, .. } = &p.stmt.kind else {
            panic!("std protocol '{}' is not a protocol statement", p.name);
        };
        for m in methods {
            let owner = HOOKS
                .iter()
                .find(|row| row.hook.method() == m.name)
                .map(|row| row.protocol);
            let want = (owner == Some(p.name.as_str())).then(|| Hook::of_method(&m.name).unwrap());
            assert_eq!(
                c.hook_requirement(&p.name, &m.name),
                want,
                "{}.{}",
                p.name,
                m.name
            );
            hooks += usize::from(want.is_some());
            if owner.is_some() && want.is_none() {
                namesakes.push(format!("{}.{}", p.name, m.name));
            }
        }
    }
    assert_eq!(
        hooks,
        HOOKS.len(),
        "each hook's protocol declares its method"
    );
    assert_eq!(namesakes, ["Source.str", "Sink.str", "Iterator.iter"]);
}
