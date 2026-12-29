//! Test-only: how many static calls `jit_inline.rs` lowers as their body, and why it refuses the rest. `the_inline_table` prints the count over the repo's own programs.

use super::*;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// What a body that is inlined has.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Level {
    /// No jump, no local of its own, no write.
    Straight,
    /// Forward jumps, `match` and locals.
    Branches,
    /// A final field write.
    Write,
}

/// Why a call is not inlined.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Reason {
    /// A method with no closed set of at most [`METHOD_WAYS`] bodies.
    Receivers,
    Call,
    /// An op outside the set, by name.
    Op(String),
    Other(Refusal),
}

/// The [`Level`] of the body of `pid` called with `argc` arguments (the receiver counts), or why it is
/// not inlined.
fn classify(program: &Program, pid: ProtoId, argc: usize) -> Result<Level, Reason> {
    let proto = &program.protos[pid];
    match inline_body(program, pid, argc) {
        Ok(body) => {
            let mut level = Level::Straight;
            if proto.n_slots != proto.arity {
                level = Level::Branches;
            }
            for op in body.code(program) {
                op.jump_targets(|_| level = level.max(Level::Branches));
                if matches!(op, Op::SetField { .. }) {
                    level = Level::Write;
                }
            }
            Ok(level)
        }
        Err(Refusal::Op) => {
            let mut ips: Vec<usize> = reachable_ips(proto).into_iter().flatten().collect();
            ips.sort_unstable();
            let refused = ips.iter().map(|&ip| &proto.code[ip]);
            let mut names = refused
                .filter(|op| body_effect(program, op).is_none())
                .map(|op| {
                    let name = format!("{op:?}");
                    let name = name.split([' ', '(', '{']).next().unwrap_or_default();
                    name.to_string()
                });
            let first = names.next().unwrap_or_default();
            let calls = std::iter::once(first.clone()).chain(names).any(|name| {
                ["Call", "Spawn", "Defer"]
                    .iter()
                    .any(|p| name.starts_with(p))
            });
            Err(if calls {
                Reason::Call
            } else {
                Reason::Op(first)
            })
        }
        Err(refusal) => Err(Reason::Other(refusal)),
    }
}

/// [`classify`] of the call `op`: `None` when it is not a `CallProto` or `CallMethod`.
fn site(program: &Program, op: &Op) -> Option<Result<Level, Reason>> {
    if let Op::CallProto { proto, argc } = op {
        return Some(classify(program, *proto, *argc));
    }
    let Op::CallMethod { method, argc, .. } = op else {
        return None;
    };
    let pids = program.methods.implementors(*method);
    let Some(pids) = pids.filter(|p| p.len() <= METHOD_WAYS) else {
        return Some(Err(Reason::Receivers));
    };
    let bodies = pids.iter().map(|&pid| classify(program, pid, argc + 1));
    Some(
        bodies
            .collect::<Result<Vec<_>, _>>()
            .map(|l| l.into_iter().max().expect("implementors gives one or more")),
    )
}

#[test]
fn the_inline_report_names_the_reason() {
    let src = "\
struct P {
    n: int
    m: int
    fn inc(self) {
        self.n += 1
    }
}
enum E {
    A(int)
    B
}
fn straight(a: int, b: int) -> int { return a + b * 2 }
fn branch(a: int, b: int) -> int {
    if a > b { return a }
    return b
}
fn on_enum(e: E) -> int {
    return match e {
        E.A(n): n
        E.B: 0
    }
}
fn write(p: P, k: int) { p.n = k + 1 }
fn long(a: int) -> int { return a+a*a+a*a+a*a+a*a+a*a+a*a+a*a+a*a+a*a+a*a+a*a+a*a }
fn calls(a: int) -> int { return straight(a, a) }
fn loops(a: int) -> int {
    while a > 0 { a -= 1 }
    return a
}
fn write_then_check(p: P, k: int) {
    p.n = k
    p.m = k + 1
}
fn generates(a: int) -> Iterator[int] { yield a }
fn default(a: int, b: int = 1) -> int { return a + b }
fn text(a: int) -> str { return \"x\" }
fn built(a: int) -> str { return \"x{a}\" }
fn option(a: int) -> int? { return ?a }
fn error(a: int) -> int!str { return !\"no\" }
fn item(xs: List[int]) -> int { return xs[xs.len() - 1] }
fn write_then_item(p: P, xs: List[int]) -> int {
    p.n = 1
    return xs[0]
}
fn write_then_option(p: P) -> int? {
    p.n = 1
    return ?1
}
fn write_then_field(p: P) -> int? {
    p.n = 1
    return ?p.n
}
";
    let program = crate::compiler::compile_source(src).expect("compiles");
    let rows = [
        ("straight", 2, Ok(Level::Straight)),
        ("branch", 2, Ok(Level::Branches)),
        ("on_enum", 1, Ok(Level::Branches)),
        ("write", 2, Ok(Level::Write)),
        ("inc", 1, Ok(Level::Write)),
        ("long", 1, Err(Reason::Other(Refusal::TooLong))),
        ("calls", 1, Err(Reason::Call)),
        ("loops", 1, Err(Reason::Other(Refusal::Loop))),
        (
            "write_then_check",
            2,
            Err(Reason::Other(Refusal::WriteBeforeCheck)),
        ),
        ("generates", 1, Err(Reason::Other(Refusal::Generator))),
        ("default", 1, Err(Reason::Other(Refusal::ArgCount))),
        ("text", 1, Ok(Level::Straight)),
        ("built", 1, Err(Reason::Op("ToStr".into()))),
        ("option", 1, Ok(Level::Straight)),
        ("error", 1, Ok(Level::Straight)),
        ("item", 1, Ok(Level::Straight)),
        (
            "write_then_item",
            2,
            Err(Reason::Other(Refusal::WriteBeforeCheck)),
        ),
        ("write_then_option", 1, Ok(Level::Write)),
        (
            "write_then_field",
            1,
            Err(Reason::Other(Refusal::WriteBeforeCheck)),
        ),
    ];
    for (name, argc, want) in rows {
        let pid = program.protos.iter().position(|p| p.name == name);
        let pid = pid.unwrap_or_else(|| panic!("no proto {name}"));
        let code = &program.protos[pid].code;
        assert_eq!(classify(&program, pid, argc), want, "{name}: {code:?}");
    }
}

fn chz_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("a source directory") {
        let path = entry.expect("an entry").path();
        if path.is_dir() {
            chz_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "chz") {
            out.push(path);
        }
    }
}

/// Compile the repo's own programs, and give `visit` each with the directory it lies in. Returns how many
/// files are no program of their own.
pub(in crate::vm::jit) fn each_repo_program(
    mut visit: impl FnMut(&Program, &dyn Fn(ProtoId) -> (&'static str, String)),
) -> usize {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let root = root.canonicalize().expect("the repo");
    let mut skipped = 0;
    let dirs = [
        "std",
        "examples",
        "tests/golden",
        "tests/chz",
        "benches/chz",
    ];
    for dir in dirs {
        let mut files = Vec::new();
        chz_files(&root.join(dir), &mut files);
        for file in files {
            let program = if dir == "std" {
                // A std module's natives have a slot only when another module imports it.
                let module = file.strip_prefix(&root).expect("under the repo");
                let module = module.with_extension("").display().to_string();
                let src = format!("import {}\n", module.replace('/', "."));
                crate::compiler::compile_source(&src).ok()
            } else {
                let graph = crate::resolver::build_graph(&file).ok();
                let checked = graph.filter(|g| crate::checker::check_graph(g).is_ok());
                checked.and_then(|g| crate::compiler::compile_graph(&g).ok())
            };
            let Some(program) = program else {
                println!("skipped {}", file.display());
                skipped += 1;
                continue;
            };
            visit(&program, &|pid| {
                let module = &program.modules[program.proto_home[pid]].id.0;
                let owner = dirs.into_iter().find(|d| module.starts_with(root.join(d)));
                let path = module.strip_prefix(&root).unwrap_or(module);
                (owner.unwrap_or("other"), path.display().to_string())
            });
        }
    }
    skipped
}

/// `cargo test -p chezzi-vm --features jit the_inline_table -- --ignored --nocapture`. A call in a
/// module that many programs import counts once.
#[test]
#[ignore = "prints a table"]
fn the_inline_table() {
    let mut seen = HashSet::new();
    let mut table: BTreeMap<(&str, &str, String), usize> = BTreeMap::new();
    let skipped = each_repo_program(|program, place| {
        for (pid, proto) in program.protos.iter().enumerate() {
            let (owner, path) = place(pid);
            for (ip, op) in proto.code.iter().enumerate() {
                let Some(verdict) = site(program, op) else {
                    continue;
                };
                let line = proto.lines[ip];
                if !seen.insert((path.clone(), proto.name.clone(), line.line, line.col, ip)) {
                    continue;
                }
                let kind = if matches!(op, Op::CallProto { .. }) {
                    "fn"
                } else {
                    "method"
                };
                if verdict.is_ok() {
                    println!("inlined\t{path}:{}", line.line);
                }
                let verdict = format!("{verdict:?}");
                *table.entry((owner, kind, verdict)).or_default() += 1;
            }
        }
    });
    println!("skipped files: {skipped}");
    for ((dir, kind, verdict), n) in table {
        println!("{dir}\t{kind}\t{verdict}\t{n}");
    }
}
