//! Golden tests: order-insensitive output, the Go exit rule for a pool, the full suite program, std HOF
//! goldens, std.io/os/csv/math goldens.
//! Split out of `src/vm/golden_tests.rs`. `super::*` is the parent module.

use super::*;

/// Assert stdout is EXACTLY the `want` lines, in ANY order (sorted compare). Do NOT "fix" a caller
/// of this into an `assert_eq!` on the raw stdout: the order is nondeterministic by design.
fn assert_lines_multiset(out: &str, want: &[&str]) {
    let mut got: Vec<&str> = out.lines().collect();
    got.sort_unstable();
    let mut want: Vec<&str> = want.to_vec();
    want.sort_unstable();
    assert_eq!(got, want, "line multiset differs; got:\n{out}");
}

#[test]
fn std_io_print() {
    assert_eq!(
        golden_entry("import std.io\nfn main() {\n    io.print(\"hello\")\n}\nmain()"),
        "hello\n"
    );
}

#[test]
fn std_io_read_write_file() {
    let t = TmpDir::new();
    let data = t.0.join("data.txt").display().to_string();
    let src = format!(
        "import std.io\nimport std.fs\nfn main() {{\n    match fs.write_file(\"{data}\", \"hello\\nworld\") {{\n        ?_: io.print(\"wrote\")\n        !e: io.print(e)\n    }}\n    match fs.read_file(\"{data}\") {{\n        ?s: io.print(s)\n        !e: io.print(e)\n    }}\n}}\nmain()"
    );
    let entry = t.write("main.chz", &src);
    let (vo, _ve, vr, _) = run_file(&entry);
    assert!(vr.is_ok(), "{vr:?}");
    assert_eq!(vo, "wrote\nhello\nworld\n");
}

#[test]
fn std_io_read_missing_file_errs() {
    // The error text comes from the same `std::fs` call, so it matches; we only
    // assert the Err branch is taken (deterministic regardless of OS message).
    let src = "import std.io\nimport std.fs\nfn main() {\n    match fs.read_file(\"/no/such/chezzi/path/xyz\") {\n        ?s: io.print(s)\n        !e: io.print(\"err\")\n    }\n}\nmain()";
    assert_eq!(golden_entry(src), "err\n");
}

#[test]
#[cfg(target_os = "linux")]
fn read_file_caps_oversized_input() {
    // /dev/zero is unbounded; read_file must return an Err (the size cap), not OOM.
    let src = "import std.io\nimport std.fs\nfn main() {\n    match fs.read_file(\"/dev/zero\") {\n        ?s: io.print(\"ok\")\n        !e: io.print(\"capped\")\n    }\n}\nmain()";
    assert_eq!(golden_entry(src), "capped\n");
}

#[test]
fn std_io_read_line_consumes_injected_stdin() {
    use crate::native::{HostConfig, Stdin};
    let src = "import std.io\nfn main() {\n    match io.read_line() {\n        ?l: io.print(\"got {l}\")\n        None: io.print(\"eof\")\n    }\n    match io.read_line() {\n        ?l: io.print(l)\n        None: io.print(\"eof\")\n    }\n}\nmain()";
    let out = golden_entry_cfg(src, || HostConfig {
        stdin: Stdin::lines(["alpha".to_string()]),
        ..Default::default()
    });
    assert_eq!(out, "got alpha\neof\n");
}

/// `io.read_all()` drains the WHOLE remaining stdin to EOF as one `str` (Python `sys.stdin.read()`).
/// Over the injected `Lines` source it reconstructs each line + `\n` (the injected queue is newline-
/// stripped), so two lines come back as "line0\nline1\n". Single entry task ⇒ deterministic exact
/// assert. Also pins `read_all` is NOT `Kind::Blocking` (an offloaded call would hit `OffloadHost`'s
/// stdio `unreachable!`).
#[test]
fn std_io_read_all_drains_injected_stdin() {
    use crate::native::{HostConfig, Stdin};
    let src = "import std.io\nfn main() {\n    io.print(io.read_all())\n}\nmain()";
    let out = golden_entry_cfg(src, || HostConfig {
        stdin: Stdin::lines(["héllo".to_string(), "wörld".to_string()]),
        ..Default::default()
    });
    // read_all = "héllo\nwörld\n"; print adds one more \n.
    assert_eq!(out, "héllo\nwörld\n\n");
}

/// `io.read_char()` yields ONE Unicode scalar (a 1-char `str` — Chezzi has no `char` scalar) per call,
/// `None` at EOF. Over injected `Lines` the virtual stream is line0 chars + a reconstructed `\n` +
/// line1 chars… — so "aé" reads as 'a', 'é' (a 2-byte scalar returned WHOLE), then '\n', then `None`.
/// Single entry task ⇒ deterministic exact assert.
#[test]
fn std_io_read_char_yields_scalars_then_eof() {
    use crate::native::{HostConfig, Stdin};
    let src = "import std.io\nfn main() {\n    while true {\n        match io.read_char() {\n            ?c: io.print(\"[{c}]\")\n            None {\n                io.print(\"done\")\n                break\n            }\n        }\n    }\n}\nmain()";
    let out = golden_entry_cfg(src, || HostConfig {
        stdin: Stdin::lines(["aé".to_string()]),
        ..Default::default()
    });
    // 'a', 'é', then the reconstructed '\n' (prints `[`, newline, `]`), then None → done.
    assert_eq!(out, "[a]\n[é]\n[\n]\ndone\n");
}

/// `io.input(prompt)` = print the prompt (no newline) + flush + `read_line`. Under the BUFFERED sink
/// (every test helper + embedder) `flush` is a no-op and the prompt simply lands in the captured
/// `out`. Also pins that neither fn is `Kind::Blocking` (an offloaded call
/// would hit `OffloadHost`'s stdio `unreachable!`).
#[test]
fn std_io_input_prompt_then_line_and_flush_is_a_noop() {
    use crate::native::{HostConfig, Stdin};
    let src = "import std.io\nfn main() {\n    io.flush()\n    match io.input(\"p: \") {\n        ?l: io.print(\"got {l}\")\n        None: io.print(\"eof\")\n    }\n}\nmain()";
    let out = golden_entry_cfg(src, || HostConfig {
        stdin: Stdin::lines(["ada".to_string()]),
        ..Default::default()
    });
    assert_eq!(out, "p: got ada\n");
}

/// stdin is ONE shared, consumable source that EVERY task reads (Go's `os.Stdin` / Python's
/// `sys.stdin`), at the `spawn`/nursery task-entry path: 3 lines, 2 spawned readers + the entry
/// reader ⇒ each line is read exactly ONCE, by SOME reader, and nobody sees a false EOF.
///
/// Every reader prints the same `got {v}` tag, so the line MULTISET is assignment-independent —
/// which is the point: WHICH task gets a given line is nondeterministic BY DESIGN.
/// Do NOT "fix" this back to an exact-stdout `assert_eq!`; that is a designed flake. A false EOF
/// would add an `eof` line; a duplicated line would repeat a `got` line. Both change the multiset.
#[test]
fn spawned_tasks_share_stdin_exactly_once() {
    use crate::native::{HostConfig, Stdin};
    let src = "import std.io\nfn t() {\n    match io.read_line() {\n        ?v: io.print(\"got {v}\")\n        None: io.print(\"eof\")\n    }\n}\nfn main() {\n    parallel {\n        spawn: t()\n        spawn: t()\n    }\n    t()\n}\nmain()";
    let out = golden_entry_cfg_lines(src, || HostConfig {
        stdin: Stdin::lines(["a".to_string(), "b".to_string(), "c".to_string()]),
        ..Default::default()
    });
    assert_lines_multiset(&out, &["got a", "got b", "got c"]);
}

/// Same shared-stdin contract at the OTHER task-entry family: a std-pool job (`Executor.submit`).
/// An invariant enforced at one seam is not enforced.
#[test]
fn executor_tasks_share_stdin_exactly_once() {
    use crate::native::{HostConfig, Stdin};
    let src = "import std.io\nimport Executor from std.concurrency.executor\nfn t() {\n    match io.read_line() {\n        ?v: io.print(\"got {v}\")\n        None: io.print(\"eof\")\n    }\n}\nfn main() {\n    e := Executor.new(1)\n    e.submit(fn(_): t())\n    e.submit(fn(_): t())\n    e.shutdown()\n    t()\n}\nmain()";
    let out = golden_entry_cfg_lines(src, || HostConfig {
        stdin: Stdin::lines(["a".to_string(), "b".to_string(), "c".to_string()]),
        ..Default::default()
    });
    assert_lines_multiset(&out, &["got a", "got b", "got c"]);
}

#[test]
fn std_io_eprint_goes_to_stderr_not_stdout() {
    let src = "import std.io\nfn main() {\n    io.eprint(\"to stderr\")\n    io.print(\"to stdout\")\n}\nmain()";
    // stdout has only the print line, stderr has only the eprint line.
    assert_eq!(golden_entry(src), "to stdout\n");
    let t = TmpDir::new();
    let entry = t.write("main.chz", src);
    let (out, err, res, _) = run_file(&entry);
    assert!(res.is_ok());
    assert_eq!(out, "to stdout\n");
    assert_eq!(err, "to stderr\n");
}

#[test]
fn std_log_defaults_to_stderr() {
    // std.log: default min level INFO → debug() dropped, info/warn land on STDERR (not stdout),
    // formatted "LEVEL message" in order.
    let src = "import std.log\nfn main() {\n    lg := log.new()\n    lg.info(\"served\")\n    lg.debug(\"noisy\")\n    lg.warn(\"careful\")\n}\nmain()";
    assert_eq!(golden_entry(src), ""); // nothing on stdout
    let t = TmpDir::new();
    let entry = t.write("main.chz", src);
    let (out, err, res, _) = run_file(&entry);
    assert!(res.is_ok());
    assert_eq!(out, "");
    assert_eq!(err, "INFO served\nWARN careful\n");
}

#[test]
fn std_os_args_and_env() {
    use crate::native::HostConfig;
    let src = "import std.io\nimport std.os\nfn main() {\n    for a in os.args() {\n        io.print(a)\n    }\n    match os.env(\"CHEZZI_TEST_VAR\") {\n        ?v: io.print(v)\n        None: io.print(\"no var\")\n    }\n}\nmain()";
    let out = golden_entry_cfg(src, || HostConfig {
        args: vec!["x".to_string(), "y".to_string()],
        env: std::sync::Arc::new(std::sync::Mutex::new(
            [("CHEZZI_TEST_VAR".to_string(), "hi".to_string())]
                .into_iter()
                .collect(),
        )),
        ..Default::default()
    });
    assert_eq!(out, "x\ny\nhi\n");
}

#[test]
fn std_os_env_missing_is_none() {
    use crate::native::HostConfig;
    let src = "import std.io\nimport std.os\nfn main() {\n    match os.env(\"DEFINITELY_UNSET_XYZ\") {\n        ?v: io.print(v)\n        None: io.print(\"none\")\n    }\n}\nmain()";
    let out = golden_entry_cfg(src, HostConfig::default);
    assert_eq!(out, "none\n");
}

#[test]
fn std_os_getcwd_ok() {
    let src = "import std.io\nimport std.os\nfn main() {\n    match os.getcwd() {\n        ?p: io.print(\"ok\")\n        !e: io.print(\"err\")\n    }\n}\nmain()";
    assert_eq!(golden_entry(src), "ok\n");
}

/// TICKET-198 — a missing defaulted field runs its default as a frame while the decode walk holds
/// decoded siblings, list elements and map values. Under GC stress (collect before every
/// instruction) they must stay rooted: before the operand-stack rooting this frees `xs[0]`.
#[test]
fn json_decode_field_defaults_survive_gc_stress() {
    let src = r#"import std.json
fn mk() -> List[str] {
    junk := []
    for i in 0..20 {
        junk.push("{i}")
    }
    return ["{junk.len()}"]
}
struct In {
    w: str
    tags: List[str] = mk()
}
struct Out {
    xs: List[In]
    m: Map[str, In]
    name: str = "d" + "1"
}
match json.decode[Out](r'{"xs":[{"w":"a"},{"w":"b"},{"w":"c"}],"m":{"k":{"w":"q"}}}') {
    ?o: print(o)
    !e: print(e)
}
"#;
    assert_eq!(
        vm_run_file_stress(src, crate::native::HostConfig::default()),
        "Out(xs=[In(w='a', tags=['20']), In(w='b', tags=['20']), In(w='c', tags=['20'])], m={'k': In(w='q', tags=['20'])}, name='d1')\n"
    );
}

/// TICKET-198 — the map and tuple arms: a map value and a tuple element are decoded, then a later
/// sibling runs a default. Under GC stress each built child must stay rooted until its container
/// owns it.
#[test]
fn json_decode_map_and_tuple_children_survive_gc_stress() {
    let src = r#"import std.json
fn mk() -> List[str] {
    junk := []
    for i in 0..20 {
        junk.push("{i}")
    }
    return ["{junk.len()}"]
}
struct In {
    w: str
    tags: List[str] = mk()
}
match json.decode[Map[str, In]](r'{"a":{"w":"x"},"b":{"w":"y"}}') {
    ?m: print(m)
    !e: print(e)
}
match json.decode[(In, In)](r'[{"w":"p"},{"w":"q"}]') {
    ?t: print(t)
    !e: print(e)
}
"#;
    assert_eq!(
        vm_run_file_stress(src, crate::native::HostConfig::default()),
        "{'a': In(w='x', tags=['20']), 'b': In(w='y', tags=['20'])}\n(In(w='p', tags=['20']), In(w='q', tags=['20']))\n"
    );
}

/// A `Schema` type's `read` runs as a frame of the decode walk, and can park, while the walk holds
/// decoded siblings; `json.encode` holds the text pieces while a `to_json` runs. Under GC stress all
/// of them must stay rooted. The members are written out: this harness expands no macro.
#[test]
fn json_schema_read_and_write_survive_gc_stress() {
    let src = r#"import std.json
import Schema, Decoder, Encoder from std.codec
struct In(Schema) {
    w: str
    fn read(decoder: Decoder) -> In! {
        return ?In(decoder.field("w")?.str()?)
    }
    fn write(self, encoder: Encoder) {
        encoder.out.begin_object()
        encoder.out.key("w")
        encoder.out.str(self.w)
        encoder.out.end_object()
    }
}
struct Slow(Schema) {
    w: str
    fn read(decoder: Decoder) -> Slow! {
        w := decoder.str()?
        ch: Channel[str] = Channel[str]()
        spawn {
            ch.send(w + "!")
        }
        got := ch.recv() else {
            return !"closed"
        }
        return ?Slow(got)
    }
    fn write(self, encoder: Encoder) {
        encoder.out.str(self.w)
    }
}
struct Out {
    xs: List[In]
    m: Map[str, Slow?]
    t: (Slow, In)
    s: str
}
match json.decode[Out](r'{"xs":[{"w":"a"},{"w":"b"}],"m":{"k":"q","n":null},"t":["p",{"w":"c"}],"s":"z"}') {
    ?o {
        print(o)
        print(json.encode(o))
    }
    !e: print(e)
}
"#;
    assert_eq!(
        vm_run_file_stress(src, crate::native::HostConfig::default()),
        "Out(xs=[In(w='a'), In(w='b')], m={'k': Slow(w='q!'), 'n': None}, t=(Slow(w='p!'), In(w='c')), s='z')\n{\"xs\":[{\"w\":\"a\"},{\"w\":\"b\"}],\"m\":{\"k\":\"q!\",\"n\":null},\"t\":[\"p!\",{\"w\":\"c\"}],\"s\":\"z\"}\n"
    );
}

/// Go's exit rule under `gc_stress` (collect before every instruction): a pool the program never
/// shuts down is a set of daemon workers, killed at `main`'s end, so a job still asleep at that
/// point never runs and mutates nothing. The run must end cleanly (no UAF, no abort) with no output.
#[test]
fn a_pool_not_shut_down_is_killed_at_main_end_under_gc_stress() {
    let src = "\
import std.concurrency
import Executor from std.concurrency.executor
import std.time
xs := [1, 2, 3]
fn worker() {
    time.sleep_ms(300)
    recover: xs.push(99)
    junk := []
    for i in 0..30 {
        junk.push([\"{i}\", \"{i + 1}\"])
    }
}
fn main() {
    ex := Executor.new(1)
    _ := ex.submit(fn(_): worker())
}
main()";
    let t = TmpDir::new();
    let entry = t.write("main.chz", src);
    let graph = crate::resolver::build_graph(&entry).unwrap();
    let program = crate::compiler::compile_graph(&graph).unwrap();
    let mut vm = Vm::new(Arc::new(program));
    vm.gc_stress = true;
    vm.host = crate::native::HostConfig::default();
    vm.run().unwrap();
    assert_eq!(vm.out, b"", "a job killed at main's end printed");
}

/// Bug 3 — a module-qualified generic fn (`geo.empty_list[int]()`) type-checks AND runs
/// (type args are erased, so this exercises the checker fix end-to-end).
#[test]
fn qualified_generic_fn_turbofish() {
    let geo = (
        "geo.chz",
        "fn empty_list[T]() -> List[T] {\n    return []\n}\n",
    );
    let main = (
        "main.chz",
        "import geo\nfn main() {\n    xs := geo.empty_list[int]()\n    xs.push(1)\n    print(xs)\n    ys: List[str] = geo.empty_list()\n    print(ys)\n}\nmain()",
    );
    assert_eq!(golden_file_entry(&[geo, main], "main.chz"), "[1]\n[]\n");
}

/// A from-imported global RE-DECLARED at module scope (`:=`) is the module's OWN binding — assigning
/// it is legal and runs (the rebind gate must not fire on a name the import no longer
/// owns).
#[test]
fn from_import_then_module_scope_redeclare() {
    let st = ("st.chz", "COUNT := 0\n");
    let main = (
        "main.chz",
        "import COUNT from st\nCOUNT := COUNT + 1\nCOUNT = COUNT + 1\nfn main() {\n    print(COUNT)\n}\nmain()",
    );
    assert_eq!(golden_file_entry(&[st, main], "main.chz"), "2\n");
}

/// Bug 4 acceptance: the std string module is `std.string`, so importing it UN-aliased does not
/// bind the reserved name `str` — the global `str` type and the qualified module member both work in
/// the SAME module.
#[test]
fn import_std_string_and_str_ctor() {
    let src = "import std.string
struct S(string.Stringable) {
    fn str(self) -> str {
        return \"--a\"
    }
}
fn main() {
    x: str = \"5\"
    print(x)
    print(S())
}\nmain()";
    assert_eq!(golden_entry(src), "5\n--a\n");
}

#[test]
fn std_str_pure_chezzi_with_mixed_native_import() {
    // std.binary is a real Chezzi file (std/binary.chz); std.io is native — both in one program.
    let src = "import std.io\nimport std.binary as bin\nfn main() {\n    io.print(bin.join([b\"61\", b\"62\"], b\"\").decode_lossy())\n    if bin.starts_with(b\"abc\", b\"ab\") {\n        io.print(\"prefix\")\n    }\n    for part in bin.split(b\"a,b,c\", b\",\") {\n        io.print(part.decode_lossy())\n    }\n}\nmain()";
    assert_eq!(golden_entry(src), "6162\nprefix\na\nb\nc\n");
}

/// `str.pad_left`: the never-shrinks rule, and the same truncated-cycle rule for a multi-char fill (it used to
/// overshoot `width`). Codepoints, not bytes — a non-ASCII fill char counts as 1.
#[test]
fn str_pad_left_cycles_the_fill_and_never_shrinks() {
    for (recv, args, want) in [
        (r#""a""#, r#"4, "xy""#, "xyxa"),
        (r#""ab""#, r#"7, "xyz""#, "xyzxyab"),
        (r#""7""#, r#"3, "0""#, "007"),
        (r#""12345""#, r#"3, "0""#, "12345"),
        (r#""a""#, r#"-5, "0""#, "a"),
        // `width = i64::MIN`: the string comes back unchanged — no
        // `integer overflow in Sub` fault (Chezzi `-` is checked).
        (r#""ab""#, r#"-9223372036854775808, "x""#, "ab"),
        (r#""é""#, r#"3, "ü""#, "üüé"),
        (r#""a""#, r#"4, "日本""#, "日本日a"),
    ] {
        let src = format!("fn main() {{\n    print({recv}.pad_left({args}))\n}}\nmain()");
        assert_eq!(
            golden_entry(&src),
            format!("{want}\n"),
            "mismatch for `{recv}.pad_left({args})`"
        );
    }
}

/// An empty `fill` faults EAGERLY: a `width` the
/// receiver already satisfies does not excuse it.
#[test]
fn str_pad_left_empty_fill_faults() {
    for (recv, args) in [(r#""a""#, r#"5, """#), (r#""abc""#, r#"1, """#)] {
        let src = format!("fn main() {{\n    print({recv}.pad_left({args}))\n}}\nmain()");
        let msg = golden_entry_fault(&src);
        assert!(
            msg.contains("pad_left: fill must not be empty"),
            "unexpected fault for `{recv}.pad_left({args})`: {msg}"
        );
    }
}

#[test]
fn native_returned_heap_values_survive_gc_stress() {
    use crate::native::HostConfig;
    // Each os.args() call allocates a fresh heap list (immediately garbage); under stress the
    // collector runs every instruction. A dangling handle in native lowering would panic here.
    let src = "import std.io\nimport std.os\nfn main() {\n    n := 0\n    while n < 300 {\n        xs := os.args()\n        n += 1\n    }\n    io.print(\"done {n}\")\n}\nmain()";
    let cfg = HostConfig {
        args: vec!["a".to_string()],
        ..Default::default()
    };
    let out = vm_run_file_stress(src, cfg);
    assert_eq!(out, "done 300\n");
}

/// A spread of programs exercising every feature class, each with its expected outcome.
const PROGRAMS: &[(&str, Result<&str, &str>)] = &[
    // arithmetic + promotion + truncation
    (
        "print(7 / 2)\nprint(1 + 2.0)\nprint(2.5 * 2.0)\nprint(10 % 3)",
        Ok("3\n3.0\n5.0\n1\n"),
    ),
    // string concat + interpolation + escapes
    (
        "fn main() {\n    n := \"x\"\n    print(\"a{n}b {1 + 2} {{lit}}\")\n}\nmain()",
        Ok("axb 3 {lit}\n"),
    ),
    // comparison + equality + bool logic
    (
        "print(1 < 2)\nprint(2 == 2.0)\nprint(true and false)\nprint(false or true)\nprint(not true)",
        Ok("true\ntrue\nfalse\ntrue\nfalse\n"),
    ),
    // lists, indexing, len
    (
        "print([1, 2, 3])\nprint([10, 20, 30][2])\nprint([1, 2].len())",
        Ok("[1, 2, 3]\n30\n2\n"),
    ),
    // structs + methods
    (
        "struct P {\n    x: int\n    y: int\n    fn sum(self) -> int {\n        return self.x + self.y\n    }\n}\nfn main() {\n    p := P(3, 4)\n    print(p)\n    print(p.sum())\n}\nmain()",
        Ok("P(x=3, y=4)\n7\n"),
    ),
    // enums + match + payload binding
    (
        "enum S {\n    C(int)\n    Sq(int)\n}\nfn a(s: S) -> int {\n    match s {\n        S.C(r) { return r * r }\n        S.Sq(n) { return n * n }\n    }\n}\nfn main() {\n    print(a(S.C(3)))\n    print(a(S.Sq(4)))\n}\nmain()",
        Ok("9\n16\n"),
    ),
    // generic enum (type-erased): same enum at two element types + match payload substitution
    (
        "enum Tree[T] {\n    Leaf\n    Node(T, Tree[T], Tree[T])\n}\nfn sum(t: Tree[int]) -> int {\n    match t {\n        Tree.Leaf { return 0 }\n        Tree.Node(v, l, r) { return sum(l) + v + sum(r) }\n    }\n}\nfn main() {\n    t: Tree[int] = Tree.Node(2, Tree.Node(1, Tree.Leaf, Tree.Leaf), Tree.Node(3, Tree.Leaf, Tree.Leaf))\n    print(sum(t))\n}\nmain()",
        Ok("6\n"),
    ),
    // closures
    (
        "fn adder(n: int) -> fn(int) -> int {\n    return fn(x: int) -> int: x + n\n}\nfn main() {\n    f := adder(10)\n    print(f(5))\n}\nmain()",
        Ok("15\n"),
    ),
    // ? operator (Ok + Err propagation)
    (
        "fn d(a: int, b: int) -> int! {\n    if b == 0 {\n        return !\"zero\"\n    }\n    return ?(a / b)\n}\nfn use() -> int! {\n    r := d(10, 0)?\n    return ?r\n}\nfn main() {\n    match use() {\n        ?v: print(v)\n        !e: print(e)\n    }\n}\nmain()",
        Ok("zero\n"),
    ),
    // for + while loops
    (
        "fn main() {\n    t := 0\n    for i in 0..100 {\n        t += i\n    }\n    print(t)\n    n := 5\n    while n > 0 {\n        n -= 1\n    }\n    print(n)\n}\nmain()",
        Ok("4950\n0\n"),
    ),
    // builtins
    (
        "print(List.from_iter(0..4))\nprint((\"7\".try_into[int]() ?? 0) + 1)\nprint((3).into[float]())\nprint([1, 2, 3].len())\nprint(\"42\")",
        Ok("[0, 1, 2, 3]\n8\n3.0\n3\n42\n"),
    ),
    // recursion
    (
        "fn fib(n: int) -> int {\n    if n < 2 {\n        return n\n    }\n    return fib(n - 1) + fib(n - 2)\n}\nfn main() {\n    print(fib(15))\n}\nmain()",
        Ok("610\n"),
    ),
    // inferred return type (no `-> T`): runtime is unaffected
    (
        "fn add(a: int, b: int) -> int {\n    return a + b\n}\nfn classify(n: int) -> int? {\n    if n == 0 {\n        return ?0\n    }\n    return None\n}\nfn main() {\n    print(add(2, 3))\n    match classify(0) {\n        ?v: print(v)\n        None: print(\"none\")\n    }\n}\nmain()",
        Ok("5\n0\n"),
    ),
    // expression-valued match (multiline) + if (inline)
    (
        "fn lookup(k: int) -> int? {\n    if k == 0 {\n        return None\n    }\n    return ?k\n}\nfn main() {\n    found := match lookup(7) {\n        ?v: v\n        None: -1\n    }\n    print(found)\n    sign := if found > 0: \"pos\" else: \"neg\"\n    print(sign)\n    none := match lookup(0) {\n        ?v: v\n        None: -1\n    }\n    print(none)\n}\nmain()",
        Ok("7\npos\n-1\n"),
    ),
    // ----- M6: core-type methods (str) -----
    (
        "print(\"abcd\".len())\nprint(\"Hi There\".upper())\nprint(\"Hi There\".lower())\nprint(\"  pad  \".trim())",
        Ok("4\nHI THERE\nhi there\npad\n"),
    ),
    // str conforms to Error: error() returns the string itself
    ("print(\"boom\".error())", Ok("boom\n")),
    // Go-style Result[T, E]: custom struct error (T!E), match, error() dispatch
    (
        "struct DbErr {\n    code: int\n    fn error(self) -> str {\n        return \"db {self.code}\"\n    }\n}\nfn q(ok: bool) -> int!DbErr {\n    if ok {\n        return ?1\n    }\n    return !DbErr(503)\n}\nfn main() {\n    match q(false) {\n        ?v: print(v)\n        !e: print(e.error())\n    }\n    match q(true) {\n        ?v: print(v)\n        !e: print(e.error())\n    }\n}\nmain()",
        Ok("db 503\n1\n"),
    ),
    // default-Error path: Err(str) flows as Result[int, Error], consumed via error()
    (
        "fn parse(ok: bool) -> int! {\n    if ok {\n        return ?42\n    }\n    return !\"bad input\"\n}\nfn main() {\n    match parse(false) {\n        ?v: print(v)\n        !e: print(e.error())\n    }\n}\nmain()",
        Ok("bad input\n"),
    ),
    // ----- M11 Phase B: recover boundary -----
    // recover catches index-OOB; Ok path wraps the trailing value
    (
        "fn main() {\n    r := recover {\n        [1, 2][9]\n    }\n    match r {\n        ?v: print(\"ok {v}\")\n        !e: print(\"recovered: {e.error()}\")\n    }\n}\nmain()",
        Ok("recovered: index 9 out of bounds (len 2)\n"),
    ),
    // recover catches divide-by-zero
    (
        "fn main() {\n    r := recover {\n        10 / 0\n    }\n    match r {\n        ?v: print(v)\n        !e: print(\"err: {e.error()}\")\n    }\n}\nmain()",
        Ok("err: division by zero\n"),
    ),
    // recover catches integer overflow
    (
        "fn main() {\n    r := recover {\n        9223372036854775807 * 2\n    }\n    match r {\n        ?v: print(v)\n        !e: print(\"ovf\")\n    }\n}\nmain()",
        Ok("ovf\n"),
    ),
    // recover ok-path wraps the value
    (
        "fn main() {\n    r := recover: 2 + 3\n    match r {\n        ?v: print(\"ok {v}\")\n        !e: print(\"err\")\n    }\n}\nmain()",
        Ok("ok 5\n"),
    ),
    // a fault three calls deep is caught at the boundary (no per-call wrapping)
    (
        "fn a() -> int {\n    return b()\n}\nfn b() -> int {\n    return c()\n}\nfn c() -> int {\n    return [1][9]\n}\nfn main() {\n    r := recover {\n        a()\n    }\n    match r {\n        ?v: print(v)\n        !e: print(\"deep recovered\")\n    }\n}\nmain()",
        Ok("deep recovered\n"),
    ),
    // `?` inside recover short-circuits to `r` (try-block): the Err lands in `r`, and code
    // AFTER the recover still runs — the enclosing fn returns a plain str, so this only works
    // if `?` did NOT exit the function.
    (
        "fn d(b: int) -> int! {\n    if b == 0 {\n        return !\"zero\"\n    }\n    return ?(10 / b)\n}\nfn use() -> str {\n    r := recover {\n        x := d(0)?\n        x + 1\n    }\n    match r {\n        ?v { return \"ok\" }\n        !e { return \"caught {e.error()}\" }\n    }\n}\nfn main() {\n    print(use())\n}\nmain()",
        Ok("caught zero\n"),
    ),
    // `?` Ok path inside recover, value unwrapped, trailing expression becomes the Ok result
    (
        "fn d(b: int) -> int! {\n    return ?(10 / b)\n}\nfn main() {\n    y := 0\n    r := recover {\n        x := d(2)?\n        y = x + 1\n    }\n    match r {\n        ?_: print(\"ok {y}\")\n        !e: print(e.error())\n    }\n}\nmain()",
        Ok("ok 6\n"),
    ),
    // side effects before a caught fault PERSIST (keep semantics)
    (
        "fn main() {\n    x := 1\n    r := recover {\n        x = 99\n        [1][9]\n    }\n    match r {\n        ?v: print(\"ok\")\n        !e: print(\"recovered\")\n    }\n    print(\"x={x}\")\n}\nmain()",
        Ok("recovered\nx=99\n"),
    ),
    // nested recover, the inner boundary catches, the outer sees a normal value
    (
        "fn main() {\n    z := 0\n    r := recover {\n        inner := recover {\n            [1][9]\n        }\n        match inner {\n            ?v { z = v }\n            !e { z = 0 }\n        }\n    }\n    match r {\n        ?_: print(\"outer ok {z}\")\n        !e: print(\"outer err\")\n    }\n}\nmain()",
        Ok("outer ok 0\n"),
    ),
    // recovered value composes with `?` after the boundary\n
    (
        "fn run() -> int! {\n    r := recover: [10, 20][0]\n    v := r?\n    return ?(v + 1)\n}\nfn main() {\n    match run() {\n        ?v: print(v)\n        !e: print(e.error())\n    }\n}\nmain()",
        Ok("11\n"),
    ),
    (
        "print(\"a,b,c\".split(\",\"))\nprint(\",\".join([\"a\", \"b\", \"c\"]))",
        Ok("['a', 'b', 'c']\na,b,c\n"),
    ),
    (
        "print(\"abc\".starts_with(\"ab\"))\nprint(\"abc\".starts_with(\"z\"))\nprint(\"abc\".contains(\"b\"))\nprint(\"abc\".contains(\"q\"))",
        Ok("true\nfalse\ntrue\nfalse\n"),
    ),
    // chained core-type methods
    (
        "print(\"  Hello,World  \".trim().lower().split(\",\"))",
        Ok("['hello', 'world']\n"),
    ),
    // ----- M6: core-type methods (list) -----
    (
        "fn main() {\n    xs := [1, 2]\n    xs.push(3)\n    xs.push(4)\n    print(xs)\n    print(xs.len())\n}\nmain()",
        Ok("[1, 2, 3, 4]\n4\n"),
    ),
    // ----- error messages -----
    (
        "print(1 / 0)",
        Err("runtime error (line 1, col 7): division by zero"),
    ),
    (
        "print([1, 2][9])",
        Err("runtime error (line 1, col 7): index 9 out of bounds (len 2)"),
    ),
    (
        "print(1 + \"x\")",
        Err("runtime error (line 1, col 7): cannot apply Add to int and str"),
    ),
    (
        "fn loop(n: int) -> int {\n    return loop(n + 1)\n}\nfn main() {\n    print(loop(0))\n}\nmain()",
        Err(
            "runtime error (line 2, col 12): maximum call depth (10000) exceeded (infinite recursion?)",
        ),
    ),
    // M6 method error messages
    (
        "print(\"hi\".upper(\"extra\"))",
        Err("runtime error (line 1, col 7): upper() expects 0 argument(s), got 1"),
    ),
    (
        "print(\"hi\".frobnicate())",
        Err("runtime error (line 1, col 7): type str has no method 'frobnicate'"),
    ),
    (
        "print(\",\".join([1, 2]))",
        Err(
            "runtime error (line 1, col 7): join() expects a list of str, got an element of type int",
        ),
    ),
    (
        "print((5).upper())",
        Err("runtime error (line 1, col 8): type int has no method 'upper'"),
    ),
    // arg-eval order: a bad method/receiver with an erroring arg must report the error from the
    // arg, not the receiver — the VM evaluates args (operands) before the call.
    (
        "print((5).frob(1 / 0))",
        Err("runtime error (line 1, col 16): division by zero"),
    ),
    (
        "print(\"hi\".frob(1 / 0))",
        Err("runtime error (line 1, col 17): division by zero"),
    ),
    // ----- entry model: no auto-main; a top-level `?` exits, a bare discarded Err/None does not -----
    ("fn main() {\n    print(\"hi\")\n}", Ok("")), // main defined but never called → no output
    ("fn bad() -> int! {\n    return !\"boom\"\n}\nbad()", Ok("")), // bare top-level error → discarded, W8-2 warns, no exit
    (
        "x := (!\"oops\")?",
        Err("runtime error (line 1, col 7): unhandled error: oops"),
    ), // top-level `?` Err → unhandled error
    ("fn g() -> int? {\n    return None\n}\ng()", Ok("")), // bare None → discarded, no exit
    (
        "fn f() -> int! {\n    return !\"x\"\n}\nr := f()\nprint(\"handled\")",
        Ok("handled\n"),
    ), // Err bound = handled → no exit
    (
        "fn main() {\n    print(\"before\")\n    x := (!\"boom\")?\n    print(\"after\")\n}\nmain()",
        Ok("before\n"),
    ), // `?` inside main, main() itself is a bare discarded drop → no exit
    // a user enum shadowing `Err` is a normal value: bare one must NOT exit, `?` must reject it
    (
        "enum Signal {\n    Err(int)\n    Quiet\n}\nSignal.Err(5)\nprint(\"made it\")",
        Ok("made it\n"),
    ),
    (
        "enum Signal {\n    Err(int)\n    Quiet\n}\nfn f() -> int {\n    x := (!5)?\n    return x\n}\nf()",
        Ok(""),
    ), // f() -> int is not a carrier type: no runtime check, no W8-2 warning either
    // unhandled top-level error INSIDE a top-level block (VM: is_toplevel)
    (
        "fn bad() -> int! {\n    return !\"boom\"\n}\nif true {\n    bad()\n}\nprint(\"after\")",
        Ok("after\n"),
    ), // bare Err in `if` → discarded, no exit
    (
        "fn bad() -> int! {\n    return !\"boom\"\n}\nfor i in 0..1 {\n    bad()\n}\nprint(\"after\")",
        Ok("after\n"),
    ), // bare Err in `for` → discarded, no exit
    (
        "fn d() -> int! {\n    return !\"z\"\n}\nif true {\n    x := d()?\n    print(x)\n}",
        Err("runtime error (line 5, col 10): unhandled error: z"),
    ), // top-level `?` in block → exit
];

#[test]
fn programs_table_matches_expected() {
    for (src, expect) in PROGRAMS {
        match expect {
            Ok(want) => assert_eq!(
                vm_outcome(src).expect("program should run"),
                *want,
                "for:\n{src}"
            ),
            Err(want) => assert_eq!(&vm_outcome(src).unwrap_err(), want, "for:\n{src}"),
        }
    }
}

// A manifest `module:function` entrypoint whose fn returns `Err(..)` must surface it as an unhandled
// runtime error (rc=1), symmetric with the unhandled-top-level-Err rule — not silently discard the
// return value (routes through `run_file_inner`→`invoke_entrypoint`).
// (2026-07-18 bug-hunt: `?` in a nil entry fn used to swallow the error; the fix lets the entry be
// `-> T!` and use `?`, and this surfaces a returned Err.)
#[test]
fn manifest_entrypoint_err_surfaced() {
    let dir = TmpDir::new();
    let entry = dir.write("main.chz", "fn main() -> int! {\n    return !\"boom\"\n}\n");
    let (_out, _err, outcome, _rc) = crate::vm::run_file_entry(&entry, "main");
    let e = outcome.expect_err("entry fn returning Err must surface a runtime error");
    assert!(
        e.message.contains("unhandled error: boom"),
        "expected 'unhandled error: boom', got {:?}",
        e.message
    );
    // W13-21 — the entry call's coordinate must name the entry fn's declaration, not render a bare
    // `line 1, col 1` with no file.
    let rendered = crate::vm::format_trace(&e);
    assert!(
        rendered.contains("main.chz:1:"),
        "the entry fault must name the entry file, got {rendered}"
    );
    assert!(
        e.span.file != 0,
        "the entry span must carry the entry module's file id"
    );
}

// GUARD: an entry fn returning `Ok(..)` runs clean (rc=0) — the surfacing gate is Err/None only.
#[test]
fn manifest_entrypoint_ok_runs_clean() {
    let dir = TmpDir::new();
    let entry = dir.write(
        "main.chz",
        "fn main() -> int! {\n    print(\"ran\")\n    return ?0\n}\n",
    );
    let (out, _err, outcome, _rc) = crate::vm::run_file_entry(&entry, "main");
    assert!(
        outcome.is_ok(),
        "entry fn returning Ok must run clean, got {outcome:?}"
    );
    assert!(out.contains("ran"), "expected 'ran' in output");
}

#[test]
fn index_assign() {
    assert_golden_out(
        "xs := [1, 2, 3]\nxs[1] = 9\nxs[0] += 4\nxs[2] -= 1\nprint(xs)\n",
        "[5, 9, 2]\n",
    );
}

#[test]
fn index_assign_out_of_bounds() {
    assert_eq!(
        vm_outcome("xs := [1, 2, 3]\nxs[9] = 0\nprint(xs)\n").unwrap_err(),
        "runtime error (line 2, col 1): index 9 out of bounds (len 3)"
    );
}

#[test]
fn compound_index_oob_vs_rhs_error_order() {
    // Compound `xs[i] += rhs` on an out-of-bounds `i` where `rhs` ALSO errors: the bounds-check
    // error must win. The VM reads the target (bounds-check) before `rhs`.
    assert_eq!(
        vm_outcome("xs := [1, 2, 3]\nz := 0\nxs[5] += 1 / z\n").unwrap_err(),
        "runtime error (line 3, col 1): index 5 out of bounds (len 3)"
    );
}

#[test]
fn compound_index_oob_skips_rhs_side_effect() {
    // On an out-of-bounds compound assign, the rhs side effect must not run.
    let src = "fn side() -> int {\n    print(\"rhs ran\")\n    return 0\n}\nxs := [1, 2, 3]\nxs[5] += side()\nprint(\"after\")\n";
    assert_eq!(
        vm_outcome(src).unwrap_err(),
        "runtime error (line 6, col 1): index 5 out of bounds (len 3)",
        "for:\n{src}"
    );
}

#[test]
fn field_assign() {
    assert_golden_out(
        "struct P {\n    x: int\n    y: int\n}\np := P(1, 2)\np.x = 9\np.y += 3\nprint(p.x)\nprint(p.y)\n",
        "9\n5\n",
    );
}

// NOTE: method_type_params / param_protocol / method_default_args are full golden tests
// (`golden_*_chz_matches_expected`), which assert exact output against a literal golden.

#[test]
fn hof_param() {
    let src = "fn apply(f: fn(int) -> int, v: int) -> int {\n    return f(v)\n}\ninc := fn(x: int) -> int: x + 1\nprint(apply(inc, 4))\n";
    assert_golden_out(src, "5\n");
    assert_eq!(vm_outcome(src).unwrap(), "5\n");
}

/// Integer `sum()` must use checked arithmetic and raise the SAME recoverable
/// "integer overflow in Add" runtime error as `+`, not silently wrap.
#[test]
fn list_sum_overflow() {
    let src = "print([9223372036854775807, 1].sum())\n";
    assert_eq!(
        vm_outcome(src).unwrap_err(),
        "runtime error (line 1, col 7): integer overflow in Add",
        "for:\n{src}"
    );
    let err = vm_outcome(src).expect_err("expected a runtime error, not wraparound");
    assert!(
        err.contains("integer overflow in Add"),
        "unexpected error: {err}"
    );
}

/// A list containing any float takes the float path — would-overflow ints must NOT fault
/// (guards against the int checked_add being hoisted above any_float).
#[test]
fn list_sum_mixed_float() {
    let src = "print([9223372036854775807.0, 1.0, 0.0].sum())\n";
    assert_golden_out(src, "9.223372036854776e+18\n");
}

// ===== higher-order list methods: map / filter / fold =====
//
// These call a closure per element. On the VM each closure runs nested frames that can GC at
// instruction boundaries, so the source/result lists (and fold's accumulator) must stay rooted.
// Several tests use HEAP elements (strings / nested lists) and run under `gc_stress` so that a
// collection actually happens mid-iteration — if rooting is wrong they crash with a dangling ref.

#[test]
fn list_map_to_str_gc_stress() {
    // Each element maps to a freshly-allocated string (heap), so collection mid-map matters.
    let src = "xs := [1,2,3]\nys := xs.map(fn(x: int) -> str: \"n{x}\")\nfor y in ys {\n    print(y)\n}\n";
    assert_golden_out(src, "n1\nn2\nn3\n");
    let expected = "n1\nn2\nn3\n";
    assert_eq!(vm_outcome(src).unwrap(), expected);
    assert_eq!(
        run_capture_stress(src),
        expected,
        "VM gc_stress diverged (rooting bug?)"
    );
}

#[test]
fn list_map_to_nested_list_gc_stress() {
    // Maps each element to a nested list (heap); the result list holds heap children.
    let src = "xs := [1,2,3]\nys := xs.map(fn(x: int) -> List[int]: [x, x])\nprint(ys[1][0])\n";
    assert_golden_out(src, "2\n");
    assert_eq!(vm_outcome(src).unwrap(), "2\n");
    assert_eq!(
        run_capture_stress(src),
        "2\n",
        "VM gc_stress diverged (rooting bug?)"
    );
}

#[test]
fn list_filter_gc_stress() {
    // Filter over string elements; kept elements are heap objects pushed into the result.
    let src = "xs := [\"a\",\"bb\",\"ccc\",\"d\"]\nys := xs.filter(fn(x: str) -> bool: x.len() > 1)\nprint(ys.len())\nprint(ys[0])\n";
    assert_golden_out(src, "2\nbb\n");
    let expected = "2\nbb\n";
    assert_eq!(vm_outcome(src).unwrap(), expected);
    assert_eq!(
        run_capture_stress(src),
        expected,
        "VM gc_stress diverged (rooting bug?)"
    );
}

#[test]
fn list_fold_str_acc_gc_stress() {
    // Fold building a string accumulator (heap) — each step allocates a new acc string, so the
    // rooted accumulator slot must survive the next element's closure call.
    let src = "xs := [\"a\",\"b\",\"c\"]\ns := xs.fold(\"\", fn(a: str, x: str) -> str: a + x)\nprint(s)\n";
    assert_golden_out(src, "abc\n");
    assert_eq!(vm_outcome(src).unwrap(), "abc\n");
    assert_eq!(
        run_capture_stress(src),
        "abc\n",
        "VM gc_stress diverged (rooting bug?)"
    );
}

#[test]
fn list_sort_by_str_gc_stress() {
    // Sort heap-string elements by length; the comparator re-enters the VM and a collection can
    // fire mid-sort. The source list must stay rooted (we permute indices, not raw Values).
    let src = "xs := [\"ccc\",\"a\",\"dd\",\"b\"]\nxs.sort_by(fn(a: str, b: str) -> int: a.len() - b.len())\nfor x in xs {\n    print(x)\n}\n";
    assert_golden_out(src, "a\nb\ndd\nccc\n");
    let expected = "a\nb\ndd\nccc\n";
    assert_eq!(vm_outcome(src).unwrap(), expected);
    assert_eq!(
        run_capture_stress(src),
        expected,
        "VM gc_stress diverged (rooting bug?)"
    );
}

#[test]
fn list_sort_by_nested_list_gc_stress() {
    // Elements are nested lists (heap); sort by first element. Exercises rooting of heap children
    // across comparator calls under stress.
    let src = "xs := [[3,0],[1,0],[2,0]]\nxs.sort_by(fn(a: List[int], b: List[int]) -> int: a[0] - b[0])\nprint(xs[0][0])\nprint(xs[2][0])\n";
    assert_golden_out(src, "1\n3\n");
    assert_eq!(vm_outcome(src).unwrap(), "1\n3\n");
    assert_eq!(
        run_capture_stress(src),
        "1\n3\n",
        "VM gc_stress diverged (rooting bug?)"
    );
}

#[test]
fn map_closure_free_generic_call() {
    // Bug D: `xs.map(fn(x): ident(x))` where `ident[T](x: T) -> T` type-checks to List[int] (the
    // closure-return loop-back recovers `map`'s `U` from the nested free generic call). Runtime is
    // generic-erased, so it prints `2`.
    let src = "fn ident[T](x: T) -> T {\n    return x\n}\nfn main() {\n    xs := [1, 2, 3]\n    ys := xs.map(fn(x): ident(x))\n    print(ys[0] + 1)\n}\nmain()\n";
    assert_golden_out(src, "2\n");
    assert_eq!(vm_outcome(src).unwrap(), "2\n");
}

#[test]
fn fold_closure_free_generic_call() {
    // Bug D (adversarial-review fix): `xs.fold(0, fn(acc, x): ident(x))` where `ident[T](x: T) -> T`
    // type-checks (fold's `U` pinned `int` by `init`, closure body re-inferred `int`). The reducer
    // returns the last element via identity → `s = 3`, `print(s + 1)` = `4`. Generic-erased runtime.
    let src = "fn ident[T](x: T) -> T {\n    return x\n}\nfn main() {\n    xs := [1, 2, 3]\n    s := xs.fold(0, fn(acc, x): ident(x))\n    print(s + 1)\n}\nmain()\n";
    assert_golden_out(src, "4\n");
    assert_eq!(vm_outcome(src).unwrap(), "4\n");
}

#[test]
fn free_fn_hof_map() {
    // Bug D free-fn analog: `mymap([1,2,3], fn(x): x*2)` where `mymap[U](..., fn(int)->U) -> List[U]`
    // type-checks to List[int] (the closure-return loop-back now runs on the free-fn path too). Runtime
    // is generic-erased, so it prints `3` (ys=[2,4,6], ys[0]+1).
    let src = "fn mymap[U](xs: List[int], f: fn(int) -> U) -> List[U] {\n    return xs.map(f)\n}\nfn main() {\n    ys := mymap([1, 2, 3], fn(x): x * 2)\n    print(ys[0] + 1)\n}\nmain()\n";
    assert_golden_out(src, "3\n");
    assert_eq!(vm_outcome(src).unwrap(), "3\n");
}

#[test]
fn free_fn_hof_apply_sibling() {
    // `apply[A,B](f: fn(A)->B, a: A) -> B` with `apply(fn(x): x*2, 5)`: A pinned int by the sibling
    // value arg, B (return-only) recovered from the closure body → int, so `y + 1` = 11.
    let src = "fn apply[A, B](f: fn(A) -> B, a: A) -> B {\n    return f(a)\n}\nfn main() {\n    y := apply(fn(x): x * 2, 5)\n    print(y + 1)\n}\nmain()\n";
    assert_golden_out(src, "11\n");
    assert_eq!(vm_outcome(src).unwrap(), "11\n");
}

#[test]
fn free_fn_hof_sibling_closure_param() {
    // adversarial-review bug 1: `pair[T](f: fn()->T, g: fn(T)->int) -> int` with
    // `pair(fn(): 5, fn(x): x + 1)`. `T` is recovered from the FIRST closure's concrete return (int)
    // before the un-inferable-param probe runs, so the SECOND closure's `x: T` param is not rejected.
    // Runtime is generic-erased → prints `6`.
    let src = "fn pair[T](f: fn() -> T, g: fn(T) -> int) -> int {\n    return g(f())\n}\nfn main() {\n    print(pair(fn(): 5, fn(x): x + 1))\n}\nmain()\n";
    assert_golden_out(src, "6\n");
    assert_eq!(vm_outcome(src).unwrap(), "6\n");
}

// ----- std.io TTY detection (gaps §6) -----
/// `io.isatty()`/`isatty_stdin()`/`isatty_stderr()` each return a plain `bool` without faulting. The
/// value depends on how the harness's real fds are wired (a terminal → true, a pipe/redirect → false
/// — libtest's capture doesn't touch the fd), so we assert bool-SHAPE, NOT a fixed value.
#[test]
fn golden_isatty_via_run_file() {
    let out = golden_entry(
        "import std.io\nio.print(\"{io.isatty()}\")\nio.print(\"{io.isatty_stdin()}\")\nio.print(\"{io.isatty_stderr()}\")\n",
    );
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 3, "expected 3 isatty lines, got {out:?}");
    for line in lines {
        assert!(
            line == "true" || line == "false",
            "isatty must return a bool, got {line:?}"
        );
    }
}

// ----- std.os system query + mutation fns (gaps §6) — separated block to shrink the hand-resolved
// conflict with the concurrent std.csv task also editing this file. -----
/// setenv writes and environ/env READ the SAME per-VM HostConfig env map (gaps §6 drift-fix): after
/// `os.setenv("K","V")`, BOTH `os.env("K")` and `os.environ()["K"]` observe "V", and a seeded var
/// survives — proving one consistent env source (per-VM HostConfig, deterministic).
#[test]
fn golden_os_setenv_environ_consistency() {
    let src = "import std.os\nos.setenv(\"K\", \"V\")\nmatch os.env(\"K\") {\n    ?v: print(v)\n    None: print(\"NONE\")\n}\nprint(os.environ()[\"K\"])\nprint(os.environ()[\"SEED\"])\n";
    let out = golden_entry_cfg(src, || {
        let mut env = std::collections::HashMap::new();
        env.insert("SEED".to_string(), "1".to_string());
        crate::native::HostConfig {
            env: std::sync::Arc::new(std::sync::Mutex::new(env)),
            ..Default::default()
        }
    });
    assert_eq!(out, "V\nV\n1\n");
}

/// getpid/platform/temp_dir/home_dir: assert SHAPE (values are machine-dependent — no fixed
/// literal). pid>0, platform nonempty, temp_dir
/// nonempty, home_dir is Some/None-shaped.
#[test]
fn golden_os_queries() {
    let out = golden_entry(
        "import std.os\nprint(\"{os.getpid() > 0}\")\nprint(os.platform())\nprint(\"{os.temp_dir() != \"\"}\")\nmatch os.home_dir() {\n    ?_: print(\"H\")\n    None: print(\"NH\")\n}\n",
    );
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 4, "expected 4 os-query lines, got {out:?}");
    assert_eq!(lines[0], "true", "getpid() must be > 0");
    assert!(!lines[1].is_empty(), "platform() must be nonempty");
    assert_eq!(lines[2], "true", "temp_dir() must be nonempty");
    assert!(
        lines[3] == "H" || lines[3] == "NH",
        "home_dir() must be Some/None-shaped, got {:?}",
        lines[3]
    );
}

/// chdir(abs) -> Ok on a real dir, Err on a missing one. Takes the fs scratch lock + restores
/// cwd (chdir mutates PROCESS-GLOBAL cwd).
#[test]
fn golden_os_chdir() {
    let _g = crate::native::fs::FS_SCRATCH_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let saved = std::env::current_dir().expect("cwd");
    let out = golden_entry(
        "import std.os\nmatch os.chdir(os.temp_dir()) {\n    ?_: print(\"OK\")\n    !_: print(\"ERR\")\n}\nmatch os.chdir(\"/no/such/chezzi/dir\") {\n    ?_: print(\"OK\")\n    !_: print(\"ERR\")\n}\n",
    );
    std::env::set_current_dir(&saved).expect("restore cwd");
    assert_eq!(out, "OK\nERR\n");
}

/// environ() must yield keys in a DETERMINISTIC (sorted) order. The source is a std HashMap whose
/// iteration order is randomized per-instance, so `os_environ` sorts before lowering — otherwise two
/// separate runs (each a fresh HashMap instance) could diverge in key order. This ITERATES the map (not key-index),
/// exercising the ordering the three key-lookup tests never touch.
#[test]
fn golden_os_environ_deterministic_order() {
    let src = "import std.os\nfor k in os.environ().keys() {\n    print(k)\n}\n";
    let out = golden_entry_cfg(src, || {
        let mut env = std::collections::HashMap::new();
        for (k, v) in [
            ("zed", "1"),
            ("alpha", "2"),
            ("mid", "3"),
            ("beta", "4"),
            ("qux", "5"),
            ("cee", "6"),
            ("dee", "7"),
            ("eff", "8"),
        ] {
            env.insert(k.to_string(), v.to_string());
        }
        crate::native::HostConfig {
            env: std::sync::Arc::new(std::sync::Mutex::new(env)),
            ..Default::default()
        }
    });
    assert_eq!(out, "alpha\nbeta\ncee\ndee\neff\nmid\nqux\nzed\n");
}

/// setenv inside a spawned task must be visible to the parent after the nursery joins. The
/// M:N engine gives each worker a SHARED (Arc) handle to the one env map, not a per-worker clone, so
/// the write survives back to the parent. Process-global env, like Python `os.environ` / Go
/// `os.Setenv` (visible across threads). Without sharing, this would print "unset" instead.
#[test]
fn golden_os_setenv_visible_across_tasks() {
    let src = "import std.io\nimport std.os\nfn t() {\n    os.setenv(\"TASKVAR\", \"fromtask\")\n}\nfn main() {\n    parallel {\n        spawn: t()\n    }\n    match os.env(\"TASKVAR\") {\n        ?v: io.print(v)\n        None: io.print(\"unset\")\n    }\n}\nmain()";
    assert_eq!(
        golden_entry_cfg(src, crate::native::HostConfig::default),
        "fromtask\n"
    );
}

// ----- std.csv (gaps §7) — separate labeled block to shrink the hand-resolved conflict with the
// concurrent std.os task also editing this file. -----

/// `std.cancel` — cooperative CPU-loop cancellation on the M:N engine: a sibling's manual
/// `cancel()` aborts the polling worker early (preemption), so it has no `.expected` (cf.
/// `examples/concurrency/parallel_cancel.chz`).
#[test]
fn cancel_cpu_aborts_early_on_mn() {
    let path = fixture("examples/concurrency/cancel_cpu.chz");
    let (par_out, _e, par_res, _) = run_file_with(&path, crate::native::HostConfig::default());
    assert!(par_res.is_ok(), "{par_res:?}");
    assert_eq!(
        par_out, "worker aborted early\n",
        "the M:N engine should preempt + abort"
    );
}
