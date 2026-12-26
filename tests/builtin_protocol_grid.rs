//! Every built-in receiver kind x every std protocol: one generated bound program per cell.
//! The accepted set below is a literal expectation, not a view of the intrinsic tables.

use chezzi::base::intrinsic::RecvKind;
use chezzi::{checker, resolver};

/// `(protocol, owning module)`, with the prelude's two globals marked `-`.
const PROTOCOLS: &[(&str, &str)] = &[
    ("Add", "std.ops"),
    ("Any", "-"),
    ("Arithmetic", "std.ops"),
    ("BitAnd", "std.ops"),
    ("BitOr", "std.ops"),
    ("BitXor", "std.ops"),
    ("Collection", "std.collections"),
    ("Comparable", "std.cmp"),
    ("Contains", "std.ops"),
    ("Div", "std.ops"),
    ("Eq", "std.cmp"),
    ("Error", "-"),
    ("From", "std.convert"),
    ("Hashable", "std.cmp"),
    ("Index", "std.ops"),
    ("IndexSet", "std.ops"),
    ("Into", "std.convert"),
    ("Iterable", "std.iter"),
    ("Iterator", "std.iter"),
    ("Mod", "std.ops"),
    ("Mul", "std.ops"),
    ("Neg", "std.ops"),
    ("Num", "std.ops"),
    ("PathLike", "std.path"),
    ("Reader", "std.io"),
    ("Shl", "std.ops"),
    ("Shr", "std.ops"),
    ("Sized", "std.collections"),
    ("Slice", "std.ops"),
    ("Stringable", "std.string"),
    ("StructuralEq", "std.concurrency"),
    ("Sub", "std.ops"),
    ("TryFrom", "std.convert"),
    ("TryInto", "std.convert"),
    ("Writer", "std.io"),
];

/// The accepted protocols of each `RecvKind::ALL` row, in `RecvKind` declaration order.
/// Parameterized protocols use the receiver types in `sample`: `From[bool]` and `TryFrom[str]`
/// are the two built-in conversion cells; `Collection` uses the `Contains` element type.
const EXPECTED: &[(&str, &[&str])] = &[
    (
        "int",
        &[
            "Add",
            "Any",
            "Arithmetic",
            "BitAnd",
            "BitOr",
            "BitXor",
            "Comparable",
            "Div",
            "Eq",
            "From",
            "Hashable",
            "Mod",
            "Mul",
            "Neg",
            "Num",
            "Shl",
            "Shr",
            "Stringable",
            "StructuralEq",
            "Sub",
            "TryFrom",
        ],
    ),
    (
        "float",
        &[
            "Add",
            "Any",
            "Arithmetic",
            "Comparable",
            "Div",
            "Eq",
            "From",
            "Mod",
            "Mul",
            "Neg",
            "Num",
            "Stringable",
            "StructuralEq",
            "Sub",
            "TryFrom",
        ],
    ),
    (
        "bool",
        &[
            "Any",
            "Comparable",
            "Eq",
            "Hashable",
            "Stringable",
            "StructuralEq",
        ],
    ),
    (
        "str",
        &[
            "Add",
            "Any",
            "Collection",
            "Comparable",
            "Contains",
            "Eq",
            "Error",
            "Hashable",
            "Index",
            "Iterable",
            "PathLike",
            "Sized",
            "Slice",
            "Stringable",
            "StructuralEq",
        ],
    ),
    (
        "bytes",
        &[
            "Add",
            "Any",
            "Collection",
            "Comparable",
            "Contains",
            "Eq",
            "Hashable",
            "Index",
            "Iterable",
            "PathLike",
            "Sized",
            "Slice",
            "Stringable",
            "StructuralEq",
        ],
    ),
    (
        "bytearray",
        &[
            "Add",
            "Any",
            "Collection",
            "Comparable",
            "Contains",
            "Eq",
            "Index",
            "IndexSet",
            "Iterable",
            "PathLike",
            "Sized",
            "Slice",
            "Stringable",
            "StructuralEq",
        ],
    ),
    (
        "list",
        &[
            "Add",
            "Any",
            "Collection",
            "Comparable",
            "Contains",
            "Eq",
            "Index",
            "IndexSet",
            "Iterable",
            "Sized",
            "Slice",
            "Stringable",
            "StructuralEq",
        ],
    ),
    (
        "map",
        &[
            "Any",
            "Contains",
            "Eq",
            "Index",
            "IndexSet",
            "Iterable",
            "Sized",
            "Stringable",
            "StructuralEq",
        ],
    ),
    (
        "set",
        &[
            "Any",
            "BitAnd",
            "BitOr",
            "BitXor",
            "Collection",
            "Contains",
            "Eq",
            "Iterable",
            "Sized",
            "Stringable",
            "StructuralEq",
            "Sub",
        ],
    ),
    (
        "tuple",
        &[
            "Any",
            "Comparable",
            "Eq",
            "Hashable",
            "Stringable",
            "StructuralEq",
        ],
    ),
    (
        "struct",
        &[
            "Any",
            "Eq",
            "Iterable",
            "Iterator",
            "Stringable",
            "StructuralEq",
        ],
    ),
    (
        "cursor",
        &[
            "Any",
            "Eq",
            "Iterable",
            "Iterator",
            "Stringable",
            "StructuralEq",
        ],
    ),
    ("enum", &["Any", "Eq", "Stringable", "StructuralEq"]),
    ("option", &["Any", "Eq", "Stringable", "StructuralEq"]),
    ("result", &["Any", "Eq", "Stringable", "StructuralEq"]),
    ("func", &["Any", "Eq", "Stringable", "StructuralEq"]),
    ("protocol", &["Any", "Eq", "Stringable", "StructuralEq"]),
    (
        "channel",
        &[
            "Any",
            "Eq",
            "Iterable",
            "Sized",
            "Stringable",
            "StructuralEq",
        ],
    ),
    ("shared", &["Any", "Eq", "Stringable", "StructuralEq"]),
    ("rwshared", &["Any", "Eq", "Stringable", "StructuralEq"]),
    ("atomic", &["Any", "Eq", "Stringable", "StructuralEq"]),
    (
        "socket",
        &[
            "Any",
            "Eq",
            "Reader",
            "Stringable",
            "StructuralEq",
            "Writer",
        ],
    ),
    (
        "file",
        &[
            "Any",
            "Eq",
            "Reader",
            "Stringable",
            "StructuralEq",
            "Writer",
        ],
    ),
    ("handle", &["Any", "Eq", "Stringable", "StructuralEq"]),
];

struct Sample {
    prelude: &'static str,
    value: &'static str,
    elem: &'static str,
    item: &'static str,
    key: &'static str,
    value_ty: &'static str,
    slice: &'static str,
}

fn sample(kind: RecvKind) -> Sample {
    let plain = Sample {
        prelude: "",
        value: "0",
        elem: "int",
        item: "int",
        key: "int",
        value_ty: "int",
        slice: "int",
    };
    match kind {
        RecvKind::Int => Sample {
            value: "7",
            ..plain
        },
        RecvKind::Float => Sample {
            value: "1.5",
            ..plain
        },
        RecvKind::Bool => Sample {
            value: "true",
            ..plain
        },
        RecvKind::Str => Sample {
            value: "\"abc\"",
            elem: "str",
            item: "str",
            value_ty: "str",
            slice: "str",
            ..plain
        },
        RecvKind::Bytes => Sample {
            value: "b\"abc\"",
            value_ty: "int",
            slice: "bytes",
            ..plain
        },
        RecvKind::ByteArray => Sample {
            value: "bytearray.from_iter(b\"abc\")",
            value_ty: "int",
            slice: "bytearray",
            ..plain
        },
        RecvKind::List => Sample {
            value: "[1, 2]",
            slice: "List[int]",
            ..plain
        },
        RecvKind::Map => Sample {
            value: "{\"a\": 1}",
            elem: "(str, int)",
            item: "str",
            key: "str",
            ..plain
        },
        RecvKind::Set => Sample {
            value: "{1, 2}",
            ..plain
        },
        RecvKind::Tuple => Sample {
            value: "(1, 2)",
            ..plain
        },
        RecvKind::Struct => Sample {
            prelude: "import Iterable, Iterator from std.iter\nstruct Cur(Iterable[int], Iterator[int]) {\n    fn next(self) -> int? {\n        return None\n    }\n    fn iter(self) -> Iterator[int] {\n        return [].iter()\n    }\n}\n",
            value: "Cur()",
            ..plain
        },
        RecvKind::Cursor => Sample {
            value: "[1].iter()",
            ..plain
        },
        RecvKind::Enum => Sample {
            prelude: "enum En {\n    A\n    B\n}\n",
            value: "En.A",
            ..plain
        },
        RecvKind::Option => Sample {
            prelude: "fn ho() -> int? {\n    return ?1\n}\n",
            value: "ho()",
            ..plain
        },
        RecvKind::Result => Sample {
            prelude: "fn hr() -> int!str {\n    return ?1\n}\n",
            value: "hr()",
            ..plain
        },
        RecvKind::Func => Sample {
            prelude: "fn g(x: int) -> int {\n    return x\n}\n",
            value: "g",
            ..plain
        },
        RecvKind::Protocol => Sample {
            prelude: "protocol Sized_ {\n    fn size(self) -> int\n}\nstruct Tag(Sized_) {\n    n: int\n    fn size(self) -> int {\n        return self.n\n    }\n}\nfn mkp() -> Sized_ {\n    return Tag(1)\n}\n",
            value: "mkp()",
            ..plain
        },
        RecvKind::Channel => Sample {
            value: "Channel[int](1)",
            ..plain
        },
        RecvKind::Shared => Sample {
            prelude: "import Shared from std.concurrency\n",
            value: "Shared(1)",
            ..plain
        },
        RecvKind::RwShared => Sample {
            prelude: "import RwShared from std.concurrency\n",
            value: "RwShared(1)",
            ..plain
        },
        RecvKind::Atomic => Sample {
            prelude: "import Atomic from std.concurrency\n",
            value: "Atomic(1)",
            ..plain
        },
        RecvKind::Socket => Sample {
            prelude: "import std.net\nfn sock() -> net.Socket {\n    l := net.listen(\"127.0.0.1:0\").unwrap()\n    return net.connect(l.addr().unwrap()).unwrap()\n}\n",
            value: "sock()",
            ..plain
        },
        RecvKind::File => Sample {
            prelude: "import std.io\n",
            value: "io.stdout()",
            ..plain
        },
        RecvKind::Handle => Sample {
            prelude: "import std.ffi\n",
            value: "ffi.null()",
            ..plain
        },
    }
}

#[test]
fn every_builtin_std_protocol_cell_matches_the_literal_table() {
    assert_eq!(EXPECTED.len(), RecvKind::ALL.len());
    let root = std::env::temp_dir().join(format!(
        "chezzi-builtin-protocol-grid-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let entry = root.join("main.chz");
    let mut red = Vec::new();
    for (row, kind) in RecvKind::ALL.into_iter().enumerate() {
        let (name, accepted) = EXPECTED[row];
        assert_eq!(name, kind.name(), "EXPECTED is not in RecvKind::ALL order");
        let recv = sample(kind);
        for (protocol, owner) in PROTOCOLS {
            let args = match *protocol {
                "Iterable" | "Iterator" => format!("[{}]", recv.elem),
                "Collection" | "Contains" => format!("[{}]", recv.item),
                "Index" | "IndexSet" => format!("[{}, {}]", recv.key, recv.value_ty),
                "Slice" => format!("[{}]", recv.slice),
                "From" => "[bool]".to_string(),
                "TryFrom" => "[str]".to_string(),
                "Into" | "TryInto" => "[int]".to_string(),
                _ => String::new(),
            };
            let import = if *owner == "-"
                || recv
                    .prelude
                    .lines()
                    .any(|l| l.starts_with("import ") && l.contains(protocol))
            {
                String::new()
            } else {
                format!("import {protocol} from {owner}\n")
            };
            let src = format!(
                "{import}{}fn probe[T: {protocol}{args}](a: T) {{}}\nprobe({})\n",
                recv.prelude, recv.value
            );
            std::fs::write(&entry, &src).unwrap();
            let (got, errors) = match resolver::build_graph(&entry) {
                Ok(graph) => match checker::check_graph(&graph) {
                    Ok(()) => (true, String::new()),
                    Err(errs) => (
                        false,
                        errs.iter()
                            .map(|e| e.message.as_str())
                            .collect::<Vec<_>>()
                            .join(" | "),
                    ),
                },
                Err(err) => (false, format!("resolve: {err:?}")),
            };
            let want = accepted.contains(protocol);
            if got != want {
                red.push(format!(
                    "{} x {protocol}{args}: want {}, got {got}; {errors}\n--- program ---\n{src}",
                    kind.name(),
                    if want { "accept" } else { "reject" }
                ));
            }
        }
    }
    let _ = std::fs::remove_dir_all(&root);
    assert!(
        red.is_empty(),
        "{} of {} built-in protocol cells failed:\n{}",
        red.len(),
        RecvKind::ALL.len() * PROTOCOLS.len(),
        red.join("\n")
    );
}
