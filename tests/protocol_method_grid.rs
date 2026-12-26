//! A protocol's method name has one owner, its `protocol` decl in `std/*.chz`. One grid: every std
//! protocol with a method x receiver kind (a user struct through the operator, a user struct
//! through the bound `T: P`, a builtin through the bound). Each cell generates its program from the
//! decl's own method names, so the method that the operator calls, the method that the bound
//! grants and the decl's method must be one name for the cell to print its expected output. A
//! method renamed in a std decl renames every cell; a second copy of the name anywhere in the
//! checker or the VM then fails a cell.
//!
//! A second grid ([`every_listed_protocol_is_a_method`]) runs each protocol a built-in type lists through
//! every form a program can write.

#[path = "support/grid_cell.rs"]
mod grid_cell;

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;

use chezzi::ast::{StmtKind, Type};
use chezzi::base::hooks::{HOOKS, Hook, HookRow, Unhooked};
use chezzi::base::intrinsic::INTRINSIC_PROTO_METHODS;

/// One std protocol decl: its module, its own method names in decl order, whether every own method is
/// static (no receiver), and whether one takes a `Self` argument.
struct Decl {
    module: String,
    methods: Vec<String>,
    is_static: bool,
    takes_self: bool,
}

/// Every `protocol` decl of the embedded std, by protocol name, read with the real parser.
fn std_decls() -> HashMap<String, Decl> {
    let mut out = HashMap::new();
    for (rel, src) in chezzi::native::std_embed::STD_FILES {
        let tokens = chezzi::lexer::tokenize(src).expect("a std file lexes");
        let module = chezzi::parser::parse(tokens).expect("a std file parses");
        let module_name = format!("std.{}", rel.trim_end_matches(".chz").replace('/', "."));
        for stmt in &module.stmts {
            if let StmtKind::Protocol { name, methods, .. } = &stmt.kind {
                // A body-less line is a requirement; a bodied default is not. A
                // `@generated_by` required method is owned by the derive that generates it
                // (T5's std `Schema`), not by a std protocol method owner.
                let methods: Vec<_> = methods
                    .iter()
                    .filter(|m| {
                        m.body.is_none() && !m.attrs.iter().any(|a| a.name == "generated_by")
                    })
                    .collect();
                out.insert(
                    name.clone(),
                    Decl {
                        module: module_name.clone(),
                        methods: methods.iter().map(|m| m.name.clone()).collect(),
                        is_static: methods.iter().all(|m| {
                            !m.params
                                .first()
                                .is_some_and(|p| chezzi::ast::is_self_name(&p.name))
                        }),
                        takes_self: methods.iter().flat_map(|m| &m.params).any(
                            |p| matches!(&p.ty, Some(Type::Named { name, .. }) if name == "Self"),
                        ),
                    },
                );
            }
        }
    }
    out
}

/// What gives a std protocol its method: a `HOOKS` row, or an `Unhooked` protocol.
#[derive(Clone, Copy)]
enum Owner<'a> {
    Hook(&'a HookRow),
    Unhooked(Unhooked),
}

impl Owner<'_> {
    fn of(protocol: &str) -> Option<Owner<'static>> {
        HOOKS
            .iter()
            .find(|row| row.protocol == protocol)
            .map(Owner::Hook)
            .or_else(|| {
                Unhooked::ALL
                    .into_iter()
                    .find(|u| u.protocol() == protocol)
                    .map(Owner::Unhooked)
            })
    }

    fn method(self) -> &'static str {
        match self {
            Owner::Hook(row) => row.hook.method(),
            Owner::Unhooked(u) => u.method(),
        }
    }
}

/// One cell's program text and the stdout it must print.
struct Cell {
    name: String,
    src: String,
    want: String,
}

/// What one protocol contributes: the bound as a type parameter spells it, the methods a struct
/// `S(n: int)` declares to satisfy it, and per receiver kind the program body and its output.
struct Spec {
    bound: String,
    methods: String,
    /// The operator use on `S` values, and its output. `None` for a protocol no operator calls.
    op: Option<(String, String)>,
    /// The body of `via(a: T, b: T)`, and the call that hands it two `S` values, and the output.
    struct_call: (String, String, String),
    /// The same for a builtin receiver: the body, the call, the output.
    builtin_call: (String, String, String),
}

fn method(sig: &str, body: &str) -> String {
    format!("    fn {sig} {{\n        {body}\n    }}\n")
}

/// The spec of one protocol, with every method name read from its owner.
fn spec(protocol: &str, owner: Owner) -> Spec {
    let m = owner.method();
    let eq = Hook::Eq.method();
    let p = |body: &str| format!("print({body})");
    let arith = |sym: &str| Spec {
        bound: protocol.to_string(),
        methods: method(
            &format!("{m}(self, other: S) -> S"),
            "return S(self.n * 10 + other.n)",
        ),
        op: Some((p(&format!("S(1) {sym} S(2)")), "S(n=12)".into())),
        struct_call: (
            p(&format!("a.{m}(b)")),
            "S(1), S(2)".into(),
            "S(n=12)".into(),
        ),
        builtin_call: (p(&format!("a.{m}(b)")), "6, 2".into(), String::new()),
    };
    let row = match owner {
        Owner::Hook(row) => row,
        Owner::Unhooked(u) => return unhooked_spec(u, m),
    };
    fn unhooked_spec(u: Unhooked, m: &str) -> Spec {
        let p = |body: &str| format!("print({body})");
        match u {
            Unhooked::Error => Spec {
                bound: u.protocol().into(),
                methods: method(&format!("{m}(self) -> str"), "return \"S err\""),
                op: None,
                struct_call: (p(&format!("a.{m}()")), "S(1), S(2)".into(), "S err".into()),
                builtin_call: (
                    p(&format!("a.{m}()")),
                    "\"boom\", \"x\"".into(),
                    "boom".into(),
                ),
            },
            Unhooked::PathLike => Spec {
                bound: u.protocol().into(),
                methods: method(&format!("{m}(self) -> bytes"), "return b\"q\""),
                op: None,
                struct_call: (p(&format!("a.{m}()")), "S(1), S(2)".into(), "b'q'".into()),
                builtin_call: (p(&format!("a.{m}()")), "\"p\", \"x\"".into(), "b'p'".into()),
            },
        }
    }
    match row.hook {
        Hook::Iter => Spec {
            bound: "Iterable[int]".into(),
            methods: method(&format!("{m}(self) -> Iterator[int]"), "yield self.n"),
            op: Some(("for q in S(5) {\n    print(q)\n}".into(), "5".into())),
            struct_call: (
                p(&format!("List.from_iter(a.{m}())")),
                "S(5), S(6)".into(),
                "[5]".into(),
            ),
            builtin_call: (
                p(&format!("List.from_iter(a.{m}())")),
                "[5], [6]".into(),
                "[5]".into(),
            ),
        },
        Hook::Next => Spec {
            bound: "Iterator[int]".into(),
            methods: method(
                &format!("{m}(self) -> int?"),
                "if self.n == 0 {\n            return None\n        }\n        self.n -= 1\n        return ?self.n",
            ),
            op: Some(("for q in S(2) {\n    print(q)\n}".into(), "1\n0".into())),
            struct_call: (p(&format!("a.{m}()")), "S(2), S(2)".into(), "1".into()),
            builtin_call: (
                p(&format!("a.{m}()")),
                format!("[5].{0}(), [6].{0}()", Hook::Iter.method()),
                "5".into(),
            ),
        },
        Hook::Index => Spec {
            bound: "Index[int, int]".into(),
            methods: method(&format!("{m}(self, k: int) -> int"), "return self.n + k"),
            op: Some((p("S(5)[2]"), "7".into())),
            struct_call: (p(&format!("a.{m}(2)")), "S(5), S(6)".into(), "7".into()),
            builtin_call: (p(&format!("a.{m}(1)")), "[5, 6], [7]".into(), "6".into()),
        },
        Hook::SetIndex => {
            // `IndexSet` embeds `Index`: the struct declares the embedded read hook too.
            let read = Hook::Index.method();
            Spec {
                bound: "IndexSet[int, int]".into(),
                methods: method(&format!("{read}(self, k: int) -> int"), "return self.n + k")
                    + &method(&format!("{m}(self, k: int, v: int)"), "self.n = v"),
                op: Some(("x := S(5)\nx[0] = 9\nprint(x[0])".into(), "9".into())),
                struct_call: (
                    format!("a.{m}(0, 9)\n    print(a.{read}(0))"),
                    "S(5), S(6)".into(),
                    "9".into(),
                ),
                builtin_call: (
                    format!("a.{m}(0, 9)\n    print(a.{read}(0))"),
                    "[5], [6]".into(),
                    "9".into(),
                ),
            }
        }
        Hook::Slice => Spec {
            bound: "Slice[List[int]]".into(),
            methods: method(
                &format!("{m}(self, r: Range) -> List[int]"),
                "return [self.n]",
            ),
            op: Some((p("S(5)[0..1]"), "[5]".into())),
            struct_call: (
                p(&format!("a.{m}(0..1)")),
                "S(5), S(6)".into(),
                "[5]".into(),
            ),
            builtin_call: (
                p(&format!("a.{m}(0..1)")),
                "[5, 6], [7]".into(),
                "[5]".into(),
            ),
        },
        Hook::Str => Spec {
            bound: "Stringable".into(),
            methods: method(&format!("{m}(self) -> str"), "return \"S!\""),
            op: Some((p("S(5)"), "S!".into())),
            struct_call: (p(&format!("a.{m}()")), "S(5), S(6)".into(), "S!".into()),
            builtin_call: (p(&format!("a.{m}()")), "5, 6".into(), "5".into()),
        },
        Hook::Eq => Spec {
            bound: "Eq".into(),
            methods: method(&format!("{m}(self, other: S) -> bool"), "return true"),
            op: Some((p("S(1) == S(2)"), "true".into())),
            struct_call: (p(&format!("a.{m}(b)")), "S(1), S(2)".into(), "true".into()),
            builtin_call: (p(&format!("a.{m}(b)")), "5, 6".into(), "false".into()),
        },
        Hook::Hash => Spec {
            bound: "Hashable".into(),
            methods: method(&format!("{eq}(self, other: S) -> bool"), "return true")
                + &method(&format!("{m}(self) -> int"), "return 0"),
            op: Some((p("{S(1), S(2)}.len()"), "1".into())),
            struct_call: (p(&format!("a.{m}()")), "S(1), S(2)".into(), "0".into()),
            builtin_call: (
                p(&format!("a.{m}() == b.{m}()")),
                "5, 5".into(),
                "true".into(),
            ),
        },
        Hook::Compare => Spec {
            bound: "Comparable".into(),
            methods: method(
                &format!("{m}(self, other: S) -> int"),
                "return other.n - self.n",
            ),
            op: Some((p("S(1) < S(2)"), "false".into())),
            struct_call: (p(&format!("a.{m}(b)")), "S(1), S(2)".into(), "1".into()),
            builtin_call: (p(&format!("a.{m}(b)")), "5, 6".into(), "-1".into()),
        },
        Hook::Neg => Spec {
            bound: "Neg".into(),
            methods: method(&format!("{m}(self) -> S"), "return S(0 - self.n)"),
            op: Some((p("-S(5)"), "S(n=-5)".into())),
            struct_call: (
                p(&format!("a.{m}()")),
                "S(5), S(6)".into(),
                "S(n=-5)".into(),
            ),
            builtin_call: (p(&format!("a.{m}()")), "5, 6".into(), "-5".into()),
        },
        Hook::Contains => Spec {
            bound: "Contains[int]".into(),
            methods: method(
                &format!("{m}(self, item: int) -> bool"),
                "return item == self.n",
            ),
            op: Some((p("5 in S(5)"), "true".into())),
            struct_call: (p(&format!("a.{m}(5)")), "S(5), S(6)".into(), "true".into()),
            builtin_call: (p(&format!("a.{m}(5)")), "[5], [6]".into(), "true".into()),
        },
        Hook::Add
        | Hook::Sub
        | Hook::Mul
        | Hook::Div
        | Hook::Mod
        | Hook::BitAnd
        | Hook::BitOr
        | Hook::BitXor
        | Hook::Shl
        | Hook::Shr => {
            let mut s = arith(row.operator);
            // The builtin answer is the operator's own answer on the same two ints.
            s.builtin_call.2 = int_op(row.operator, 6, 2);
            s
        }
    }
}

/// `a <op> b` on two ints, as the language computes it (int `/` floors, as `//` does in Python).
fn int_op(op: &str, a: i64, b: i64) -> String {
    match op {
        "+" => a + b,
        "-" => a - b,
        "*" => a * b,
        "/" => a.div_euclid(b),
        "%" => a.rem_euclid(b),
        "&" => a & b,
        "|" => a | b,
        "^" => a ^ b,
        "<<" => a << b,
        ">>" => a >> b,
        other => panic!("not a binary int operator: {other}"),
    }
    .to_string()
}

fn cells() -> Vec<Cell> {
    let decls = std_decls();
    let mut protocols: Vec<&String> = decls
        .iter()
        .filter(|(_, d)| !d.methods.is_empty())
        .map(|(name, _)| name)
        .collect();
    protocols.sort();
    let mut out = Vec::new();
    for protocol in protocols {
        let decl = &decls[protocol.as_str()];
        let Some(owner) = Owner::of(protocol) else {
            // A static requirement (`from(x: S) -> Self`) or a target-keyed conversion
            // (`into(self) -> T`): no operator and no builtin grant. The decl column fails any
            // other protocol with no owner.
            continue;
        };
        let s = spec(protocol, owner);
        let import = if decl.module == "std.prelude" {
            String::new()
        } else if protocol == "IndexSet" {
            format!("import Index, IndexSet from {}\n", decl.module)
        } else if protocol == "Hashable" {
            format!("import Eq, Hashable from {}\n", decl.module)
        } else {
            format!("import {protocol} from {}\n", decl.module)
        };
        // A method that returns a cursor names `Iterator` in its signature.
        let cursor = if s.methods.contains("Iterator[") && protocol != "Iterator" {
            "import Iterator from std.iter\n"
        } else {
            ""
        };
        // A type meets a protocol only by listing it; `IndexSet` also lists its `Index` parent.
        let list = if protocol == "IndexSet" {
            format!("Index[int, int], {}", s.bound)
        } else if protocol == "Hashable" {
            // The `hash` spec also writes `eq`; listing `Eq` makes it the hook so the collision
            // dedups.
            format!("Eq, {}", s.bound)
        } else {
            s.bound.clone()
        };
        let ty = format!("{cursor}struct S({list}) {{\n    n: int\n{}}}\n", s.methods);
        let via = |body: &str| format!("fn via[T: {}](a: T, b: T) {{\n    {body}\n}}\n", s.bound);
        if let Some((op, want)) = &s.op {
            out.push(Cell {
                name: format!("{protocol}/struct/operator"),
                src: format!("{import}{ty}\n{op}\n"),
                want: want.clone(),
            });
        }
        let (body, args, want) = &s.struct_call;
        out.push(Cell {
            name: format!("{protocol}/struct/bound"),
            src: format!("{import}{ty}\n{}via({args})\n", via(body)),
            want: want.clone(),
        });
        let (body, args, want) = &s.builtin_call;
        out.push(Cell {
            name: format!("{protocol}/builtin/bound"),
            src: format!("{import}{}via({args})\n", via(body)),
            want: want.clone(),
        });
    }
    out
}

fn run(name: &str, src: &str) -> (bool, String, String) {
    let dir = std::env::temp_dir().join(format!(
        "chezzi_protocol_method_grid_{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create the cell dir");
    let path: PathBuf = dir.join(format!("{}.chz", name.replace('/', "_")));
    std::fs::write(&path, src).expect("write the cell");
    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .arg("run")
        .arg(&path)
        .output()
        .expect("run chezzi");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).trim_end().to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

/// The std protocols that only a declared type satisfies: no operator calls their methods and no
/// builtin answers them, so they have no `HOOKS` or `Unhooked` row.
const DECLARED_ONLY: [(&str, &str); 3] = [
    ("Sink", "what a `std.codec` format writes to"),
    ("Source", "what a `std.codec` format reads from"),
    ("_ToJson", "`std.json`'s private view of a `Schema` value"),
];

/// The decl column: each `HOOKS` and `Unhooked` protocol's method is the one own method of its std
/// decl, and each other std protocol with a method has only static methods (`From[S]`) or only
/// conversions keyed by their target (`Into[T]`'s `into(self) -> T`, called `x.into[T]()`; the
/// checker's gate decides, `chezzi::checker::std_target_keyed_protocols`), or is in
/// [`DECLARED_ONLY`].
#[test]
fn every_hook_method_is_its_std_decls_method() {
    let decls = std_decls();
    let mut bad = Vec::new();
    let owned = HOOKS
        .iter()
        .map(|row| (row.protocol, row.hook.method()))
        .chain(
            Unhooked::ALL
                .into_iter()
                .map(|u| (u.protocol(), u.method())),
        );
    for (protocol, method) in owned {
        match decls.get(protocol) {
            Some(d) if d.methods == [method] => {}
            Some(d) => bad.push(format!(
                "{protocol}: the owner calls '{method}', the std decl declares {:?}",
                d.methods
            )),
            None => bad.push(format!("{protocol}: no std decl")),
        }
    }
    let target_keyed = chezzi::checker::std_target_keyed_protocols();
    // A protocol with an intrinsic row is a built-in method, not a hook: the row table is its owner
    // (`Sized.len` on List/Map/Set/str/…; the builtin grid pins those cells).
    let intrinsic: std::collections::HashSet<&str> = INTRINSIC_PROTO_METHODS
        .iter()
        .map(|(protocol, _)| *protocol)
        .collect();
    for (name, d) in &decls {
        if !d.methods.is_empty()
            && Owner::of(name).is_none()
            && !d.is_static
            && !target_keyed.contains(name)
            && !intrinsic.contains(name.as_str())
            && !DECLARED_ONLY.iter().any(|(p, _)| p == name)
        {
            bad.push(format!(
                "std protocol {name} has an instance method and no hook or Unhooked owner"
            ));
        }
    }
    for (name, why) in DECLARED_ONLY {
        if !decls.contains_key(name) || Owner::of(name).is_some() || intrinsic.contains(name) {
            bad.push(format!("stale DECLARED_ONLY row {name} ({why})"));
        }
    }
    assert!(
        bad.is_empty(),
        "{} decl cells wrong:\n{}",
        bad.len(),
        bad.join("\n")
    );
}

/// The operator and bound columns, one generated program per cell.
#[test]
fn every_protocol_method_cell_calls_the_decls_name() {
    let mut bad = Vec::new();
    let cells = cells();
    for cell in &cells {
        let (ok, stdout, stderr) = run(&cell.name, &cell.src);
        if !ok || stdout != cell.want {
            bad.push(format!(
                "{}: want {:?}, got {:?} (ok={ok})\n{stderr}--- program ---\n{}",
                cell.name, cell.want, stdout, cell.src
            ));
        }
    }
    assert!(
        bad.is_empty(),
        "{} of {} cells wrong:\n{}",
        bad.len(),
        cells.len(),
        bad.join("\n")
    );
    eprintln!("protocol_method_grid: {} cells green", cells.len());
}

/// `t` in source form, each type parameter read as `int`.
fn type_text(t: &Type, params: &[String]) -> String {
    let all = |ts: &[Type]| {
        ts.iter()
            .map(|t| type_text(t, params))
            .collect::<Vec<_>>()
            .join(", ")
    };
    match t {
        Type::Named { name, .. } if params.contains(name) => "int".to_string(),
        Type::Named { name, .. } => name.clone(),
        Type::Generic(head, args, _) => format!("{head}[{}]", all(args)),
        Type::Tuple(ts) => format!("({})", all(ts)),
        Type::Qualified { .. } | Type::Func { .. } | Type::Nil(_) => {
            panic!("a std type lists a protocol argument this grid cannot spell: {t:?}")
        }
    }
}

/// A value of a built-in type: its imports, the lines that make it, two expressions of the type.
struct Receiver {
    imports: &'static str,
    setup: &'static str,
    x: &'static str,
    y: &'static str,
}

fn receiver(ty: &str) -> Option<Receiver> {
    let plain = |x, y| (("", ""), x, y);
    let handle = |imports, setup, x| ((imports, setup), x, "x");
    const CONC: &str = "import AtomicInt, Atomic, RwShared, Shared from std.concurrency\n";
    let ((imports, setup), x, y) = match ty {
        "int" => plain("7", "2"),
        "float" => plain("7.5", "2.0"),
        "bool" => plain("true", "false"),
        "str" => plain("\"abc\"", "\"b\""),
        "bytes" => plain("b\"abc\"", "b\"b\""),
        "bytearray" => plain(
            "bytearray.from_iter(b\"abc\")",
            "bytearray.from_iter(b\"b\")",
        ),
        "List" => plain("[5, 6, 7]", "[5, 7]"),
        "Map" => plain("{1: 5, 2: 6}", "{1: 5}"),
        "Set" => plain("{1, 2, 3}", "{2, 9}"),
        "Channel" => handle(
            "",
            "    c := Channel[int](3)\n    c.send(4)\n    c.send(5)\n    c.close()\n",
            "c",
        ),
        "Shared" => handle(CONC, "", "Shared(3)"),
        "RwShared" => handle(CONC, "", "RwShared(3)"),
        "Atomic" => handle(CONC, "", "Atomic(3)"),
        "AtomicInt" => handle(CONC, "", "AtomicInt(3)"),
        "File" => handle(
            "import std.io\n",
            "    f := io.open_rw(\"main.chz\") else: panic(\"open\")\n",
            "f",
        ),
        "Child" => handle(
            "import std.process\n",
            "    c := process.spawn_child(\"true\") else: panic(\"spawn\")\n",
            "c",
        ),
        "Listener" => handle(
            "import std.net\n",
            "    l := net.listen(\"127.0.0.1:0\") else: panic(\"listen\")\n",
            "l",
        ),
        "UdpSocket" => handle(
            "import std.net\n",
            "    u := net.udp_bind(\"127.0.0.1:0\") else: panic(\"bind\")\n",
            "u",
        ),
        "Socket" => handle(
            "import std.net\n",
            "    l := net.listen(\"127.0.0.1:0\") else: panic(\"listen\")\n    addr := l.addr() else: panic(\"addr\")\n    s := net.connect(addr) else: panic(\"connect\")\n",
            "s",
        ),
        _ => return None,
    };
    Some(Receiver {
        imports,
        setup,
        x,
        y,
    })
}

/// One use of a protocol's method: the operator form, if the protocol has one, and the direct call,
/// both statements over `x` and `y`. `faults` says that the use stops the program at run time. `y`
/// replaces the receiver's second value.
struct Use {
    y: Option<&'static str>,
    operator: Option<String>,
    call: String,
    faults: bool,
}

/// The uses of `protocol[args]` on the built-in `ty`; empty for a pair with no sample.
fn uses(ty: &str, protocol: &str, args: &[String]) -> Vec<Use> {
    let Some(owner) = Owner::of(protocol) else {
        // No operator reads it: a direct call is the reference.
        let call = match protocol {
            "Sized" => "print(x.len())",
            "Reader" if ty == "Socket" => "print(x.read_bytes(0))",
            "Reader" => "print(x.read_bytes(4))",
            "Writer" => "print(x.write_bytes(b\"ab\"))",
            _ => return Vec::new(),
        };
        return vec![Use {
            y: None,
            operator: None,
            call: call.into(),
            faults: false,
        }];
    };
    let m = owner.method();
    let pair = |operator: String, call: String, faults| Use {
        y: None,
        operator: Some(operator),
        call,
        faults,
    };
    let row = match owner {
        Owner::Hook(row) => row,
        Owner::Unhooked(Unhooked::Error | Unhooked::PathLike) => {
            return vec![Use {
                y: None,
                operator: None,
                call: format!("print(x.{m}())"),
                faults: false,
            }];
        }
    };
    let binary = |y, faults| Use {
        y,
        ..pair(
            format!("print(x {} y)", row.operator),
            format!("print(x.{m}(y))"),
            faults,
        )
    };
    match row.hook {
        Hook::Iter => vec![pair(
            "print([e for e in x])".into(),
            format!("print(List.from_iter(x.{m}()))"),
            false,
        )],
        // Only a cursor has it, and no decl lists it.
        Hook::Next => Vec::new(),
        // It prints the pid, which each run changes.
        Hook::Str if ty == "Child" => vec![pair(
            "print(\"{x}\" == \"{x}\")".into(),
            format!("print(x.{m}() == \"{{x}}\")"),
            false,
        )],
        Hook::Str => vec![pair(
            "print(\"{x}\")".into(),
            format!("print(x.{m}())"),
            false,
        )],
        Hook::Eq => vec![
            pair("print(x == y)".into(), format!("print(x.{m}(y))"), false),
            pair("print(x == x)".into(), format!("print(x.{m}(x))"), false),
        ],
        Hook::Hash => vec![Use {
            y: None,
            operator: None,
            call: format!("print(x.{m}())"),
            faults: false,
        }],
        Hook::Compare => vec![pair(
            "print(x < y, x > y)".into(),
            format!("print(x.{m}(y) < 0, x.{m}(y) > 0)"),
            false,
        )],
        Hook::Neg => vec![pair("print(-x)".into(), format!("print(x.{m}())"), false)],
        Hook::Index => {
            let good: &[&str] = if ty == "Map" {
                &["1", "2"]
            } else {
                &["0", "-1"]
            };
            let one = |k: &str, faults| {
                pair(
                    format!("print(x[{k}])"),
                    format!("print(x.{m}({k}))"),
                    faults,
                )
            };
            let good = good.iter().map(|k| one(k, false));
            good.chain([one("9", true)]).collect()
        }
        Hook::SetIndex => {
            let one = |k: &str, v: &str, faults| {
                pair(
                    format!("x[{k}] = {v}\n    print(x)"),
                    format!("x.{m}({k}, {v})\n    print(x)"),
                    faults,
                )
            };
            // A Map takes a new key; a sequence refuses a place it does not have.
            vec![one("1", "9", false), one("9", "9", ty != "Map")]
        }
        Hook::Slice => ["0..2", "..", "-2..9", "(0..3).by(2)"]
            .into_iter()
            .map(|r| {
                // `[..]` is the one bound-free spelling, and only inside `[]`.
                let value = if r == ".." { "0..=-1" } else { r };
                pair(
                    format!("print(x[{r}])"),
                    format!("print(x.{m}({value}))"),
                    false,
                )
            })
            .collect(),
        Hook::Contains => {
            let items: &[(&str, bool)] = match args[0].as_str() {
                "int" if ty.starts_with("byte") => &[("98", false), ("0", false), ("300", true)],
                "int" => &[("5", false), ("2", false), ("77", false)],
                "str" => &[("\"bc\"", false), ("\"\"", false), ("\"x\"", false)],
                "bytes" => &[("b\"bc\"", false), ("b\"\"", false), ("b\"x\"", false)],
                "bytearray" => &[("bytearray.from_iter(b\"bc\")", false)],
                _ => &[],
            };
            items
                .iter()
                .map(|(i, faults)| {
                    pair(
                        format!("print({i} in x)"),
                        format!("print(x.{m}({i}))"),
                        *faults,
                    )
                })
                .collect()
        }
        Hook::Add => {
            let mut out = vec![binary(None, false)];
            if ty == "int" {
                out.push(binary(Some("9223372036854775807"), true));
            }
            out
        }
        Hook::Div | Hook::Mod => {
            let mut out = vec![binary(None, false)];
            if ty == "int" {
                out.push(binary(Some("0"), true));
            }
            out
        }
        Hook::Shl | Hook::Shr => vec![binary(None, false), binary(Some("-1"), true)],
        Hook::Sub | Hook::Mul | Hook::BitAnd | Hook::BitOr | Hook::BitXor => {
            vec![binary(None, false)]
        }
    }
}

/// The rule: a protocol a built-in type lists is a method of the type. Each protocol in the list of
/// each `native struct` of `std/*.chz`, through the operator, the direct call, the call in a generic
/// body and the call through a protocol value: one output, or one error. The pairs come from the std
/// decls, so a listed protocol with no sample fails here.
#[test]
fn every_listed_protocol_is_a_method() {
    let decls = std_decls();
    let mut bad = Vec::new();
    // Each program's name and text; the first of a group is what the others must do.
    let mut programs = Vec::new();
    let mut groups: Vec<(std::ops::Range<usize>, bool)> = Vec::new();
    for (rel, src) in chezzi::native::std_embed::STD_FILES {
        let module = chezzi::parser::parse(chezzi::lexer::tokenize(src).expect("it lexes"));
        for stmt in &module.expect("a std file parses").stmts {
            let StmtKind::NativeStruct {
                name: ty,
                type_params,
                protocols,
                ..
            } = &stmt.kind
            else {
                continue;
            };
            let params: Vec<String> = type_params.iter().map(|p| p.name.clone()).collect();
            for listed in protocols {
                // `io.Reader` is the protocol `Reader`: one std file declares each name.
                let name = &listed.bound.name;
                let protocol = &name.rsplit('.').next().unwrap_or(name).to_string();
                let decl = &decls[protocol];
                // An alias (`Collection`) has no method of its own; `T.from(x)` has no receiver.
                if decl.methods.is_empty() || decl.is_static {
                    continue;
                }
                let args: Vec<String> = listed
                    .bound
                    .args
                    .iter()
                    .map(|a| type_text(a, &params))
                    .collect();
                let bound = if args.is_empty() {
                    protocol.clone()
                } else {
                    format!("{protocol}[{}]", args.join(", "))
                };
                let uses = uses(ty, protocol, &args);
                let (Some(r), false) = (receiver(ty), uses.is_empty()) else {
                    bad.push(format!("{rel}: {ty} lists {bound}: no sample"));
                    continue;
                };
                let import = if decl.module == "std.prelude" {
                    String::new()
                } else {
                    format!("import {protocol} from {}\n", decl.module)
                };
                let head = format!("{import}{}", r.imports);
                let main = |bind: &str, body: &str| {
                    format!("fn main() {{\n{bind}    {body}\n    _ := y\n}}\nmain()\n")
                };
                for u in uses {
                    let y = u.y.unwrap_or(r.y);
                    let bind = format!("{}    x := {}\n    y := {y}\n", r.setup, r.x);
                    let direct = format!("{head}{}", main(&bind, &u.call));
                    let generic = format!(
                        "{head}fn via[C: {bound}](x: C, y: C) {{\n    {}\n    _ := y\n}}\n{}",
                        u.call,
                        main(&bind, "via(x, y)")
                    );
                    let mut columns = vec![("direct", direct), ("generic", generic)];
                    // Object safety: a protocol value has no method that takes a `Self`.
                    if !decl.takes_self {
                        let bind = format!("{}    x: {bound} = {}\n    y := 0\n", r.setup, r.x);
                        columns.push(("value", format!("{head}{}", main(&bind, &u.call))));
                    }
                    if let Some(op) = &u.operator {
                        columns.insert(0, ("operator", format!("{head}{}", main(&bind, op))));
                    }
                    let start = programs.len();
                    for (column, src) in columns {
                        programs.push((
                            format!("{ty}/{bound}/{column} `{}`", u.call),
                            [("main.chz".to_string(), src)],
                        ));
                    }
                    groups.push((start..programs.len(), u.faults));
                }
            }
        }
    }
    let root = std::env::temp_dir().join(format!("chezzi-listed-method-{}", std::process::id()));
    let files: Vec<&[(String, String)]> = programs.iter().map(|(_, f)| f.as_slice()).collect();
    let outs = grid_cell::run_all(&files, &|i| root.join(i.to_string()));
    let _ = std::fs::remove_dir_all(&root);
    for (cells, faults) in groups {
        let want = &outs[cells.start];
        if want.ok == faults || !want.ok && !want.stderr.starts_with("runtime error") {
            let (name, files) = &programs[cells.start];
            bad.push(format!("{name}: {}{}", want.stderr, files[0].1));
            continue;
        }
        for i in cells.skip(1) {
            let got = &outs[i];
            if (got.ok, &got.stdout, &got.first_err) != (want.ok, &want.stdout, &want.first_err) {
                bad.push(format!(
                    "{}: want {:?} {:?}, got {:?} {:?}",
                    programs[i].0, want.stdout, want.first_err, got.stdout, got.first_err
                ));
            }
        }
    }
    let cells = programs.len();
    assert!(
        bad.is_empty(),
        "{} of {cells} cells wrong:\n{}",
        bad.len(),
        bad.join("\n")
    );
    assert!(cells > 300, "only {cells} cells ran");
}
