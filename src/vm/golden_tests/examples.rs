//! Golden tests: std.cancel, overflow, string methods, example goldens via run_file, FFI goldens,
//! trace formatting, defaults.
//! Split out of `src/vm/golden_tests.rs`. `super::*` is the parent module.

use super::*;

// ===== std.cancel TREE PROPAGATION (parent/child derivation) =====
//
// A child token derived from a parent observes the parent's cancellation/timeout transitively
// (root-to-leaves, one-directional). The link is LIVE (each node's `Shared` flag + the immediate
// parent's `Channel[Token]` registry cross a spawn as live cores), so a parent cancel is pushed
// into every already-derived descendant — including children that crossed `spawn`/`parallel`.
// Cancelling a child never touches the parent.
//
// Each test runs an inline Chezzi snippet through the real module graph (`import std.cancel`
// needs `run_file`, not the standalone compile path). The `print`s are the assertion surface.

/// A derived child observes a manual parent cancel (transitive, live link). Child starts live.
#[test]
fn cancel_child_polls_parent_cancel() {
    let out = run_cancel_snippet(
        "cancel_child_polls_parent",
        "    p := cancel.manual()\n    c := p.derive()\n    print(\"c before: {c.cancelled()}\")\n    p.cancel()\n    print(\"c after: {c.cancelled()}\")\n    match c.reason() {\n        ?r: print(\"c reason: {r}\")\n        None:    print(\"c reason: none\")\n    }\n",
    );
    assert_eq!(out, "c before: false\nc after: true\nc reason: cancelled\n");
}

/// Cancelling a child is one-directional: the parent is untouched (flag + reason stay clear).
#[test]
fn cancel_child_cancel_does_not_touch_parent() {
    let out = run_cancel_snippet(
        "cancel_child_one_directional",
        "    p := cancel.manual()\n    c := p.derive()\n    c.cancel()\n    print(\"c: {c.cancelled()}\")\n    print(\"p: {p.cancelled()}\")\n    match p.reason() {\n        ?r: print(\"p reason: {r}\")\n        None:    print(\"p reason: none\")\n    }\n",
    );
    assert_eq!(out, "c: true\np: false\np reason: none\n");
}

/// Cascade is transitive: cancelling the root cancels a grandchild with the inherited reason.
#[test]
fn cancel_transitive_grandchild() {
    let out = run_cancel_snippet(
        "cancel_transitive_grandchild",
        "    p := cancel.manual()\n    c := p.derive()\n    g := c.derive()\n    p.cancel()\n    print(\"g: {g.cancelled()}\")\n    match g.reason() {\n        ?r: print(\"g reason: {r}\")\n        None:    print(\"g reason: none\")\n    }\n",
    );
    assert_eq!(out, "g: true\ng reason: cancelled\n");
}

/// A manual parent cancel makes a derived child's `done()` channel ready (registry fan-out).
#[test]
fn cancel_child_done_ready_after_parent_cancel() {
    let out = run_cancel_snippet(
        "cancel_child_done_fanout",
        "    p := cancel.manual()\n    c := p.derive()\n    p.cancel()\n    match c.done().try_recv() {\n        ?v: print(\"done: {v}\")\n        None:    print(\"not done\")\n    }\n",
    );
    assert_eq!(out, "done: ()\n");
}

/// `done()` cascades TRANSITIVELY: a manual GRANDPARENT cancel makes a grandchild's `done()`
/// channel ready, not just `cancelled()`. `cancel()` drains each node's immediate-child registry and
/// recurses down, so the grandparent's cascade reaches it (a `wait` waiter wakes).
#[test]
fn cancel_grandchild_done_ready_after_grandparent_cancel() {
    let out = run_cancel_snippet(
        "cancel_grandchild_done_fanout",
        "    gp := cancel.manual()\n    mid := gp.derive()\n    leaf := mid.derive()\n    gp.cancel()\n    match leaf.done().try_recv() {\n        ?v: print(\"done: {v}\")\n        None:    print(\"not done\")\n    }\n",
    );
    assert_eq!(out, "done: ()\n");
}

/// `done()` cascade reaches any depth: a manual ROOT cancel makes a great-grandchild's (depth 3)
/// `done()` channel ready, proving the downward cascade recurses through every level to the leaves.
#[test]
fn cancel_great_grandchild_done_ready_after_root_cancel() {
    let out = run_cancel_snippet(
        "cancel_ggchild_done_fanout",
        "    root := cancel.manual()\n    a := root.derive()\n    b := a.derive()\n    leaf := b.derive()\n    root.cancel()\n    match leaf.done().try_recv() {\n        ?v: print(\"done: {v}\")\n        None:    print(\"not done\")\n    }\n",
    );
    assert_eq!(out, "done: ()\n");
}

/// A child of an already-elapsed timeout parent inherits the tightest deadline: it is cancelled
/// at once, its reason is "timeout", its done() is ready, and its deadline equals the parent's.
#[test]
fn cancel_child_inherits_tightest_deadline() {
    let out = run_cancel_snippet(
        "cancel_child_tightest_deadline",
        "    p := cancel.timeout(0)\n    c := p.derive()\n    print(\"c cancelled: {c.cancelled()}\")\n    match c.reason() {\n        ?r: print(\"c reason: {r}\")\n        None:    print(\"c reason: none\")\n    }\n    match c.done().try_recv() {\n        ?v: print(\"c done: {v}\")\n        None:    print(\"c not done\")\n    }\n    print(\"deadline match: {c.deadline_at() == p.deadline_at()}\")\n",
    );
    assert_eq!(
        out,
        "c cancelled: true\nc reason: timeout\nc done: ()\ndeadline match: true\n"
    );
}

/// The live link survives a task boundary: a derived child crosses `spawn`/`parallel`,
/// and a parent cancel done in the parent task BEFORE the nursery is observed by the spawned task.
/// (The name is historical — `Token` no longer has a `parent` field. The link is the child's OWN
/// `Shared` flag, which the parent's downward cascade already set, and it crosses as a LIVE core,
/// not a snapshot.) Deterministic: the parent cancelled before the spawn, so the worker only polls
/// the already-flipped flag.
#[test]
fn cancel_token_sendable_with_parent() {
    let src = "import Shared from std.concurrency\nimport std.cancel\n\nfn watch(c: cancel.Token, seen: Shared[bool]) {\n    if c.cancelled() {\n        seen.set(true)\n    }\n}\n\nfn main() {\n    p := cancel.manual()\n    c := p.derive()\n    seen := Shared(false)\n    p.cancel()\n    parallel {\n        spawn watch(c, seen)\n    }\n    print(\"observed cancel: {seen.get()}\")\n}\n\nmain()\n";
    let out = run_cancel_src("cancel_token_sendable_parent", src);
    assert_eq!(out, "observed cancel: true\n");
}

/// The free-function form `cancel.derive(parent)` is equivalent to `parent.derive()`.
#[test]
fn cancel_derive_free_fn_form() {
    let out = run_cancel_snippet(
        "cancel_derive_free_fn",
        "    p := cancel.manual()\n    c := cancel.derive(p)\n    print(\"before: {c.cancelled()}\")\n    p.cancel()\n    print(\"after: {c.cancelled()}\")\n",
    );
    assert_eq!(out, "before: false\nafter: true\n");
}

/// The registration channel is live across a spawn in BOTH directions: a worker task derives a
/// GRANDCHILD on the FAR side of a `spawn` (a `send` into the crossed child's `kids`) and parks in
/// `wait { _ := gk.done().recv() { … } }`, while a sibling cancels the ROOT on the near side (a drain of that same
/// channel, two levels up). Every round must wake — the strongest liveness proof for the downward
/// cascade, since neither half of the registry is owned by the task that reads it.
#[test]
fn cancel_cascade_crosses_tasks() {
    let src = "import std.cancel\n\
                   import std.time\n\
                   fn waiter(c: cancel.Token, out: Channel[bool]) {\n\
                   \x20   gk := c.derive()\n\
                   \x20   wait {\n\
                   \x20       _ := gk.done().recv(): out.send(true)\n\
                   \x20   }\n\
                   }\n\
                   fn canceller(root: cancel.Token) {\n\
                   \x20   time.sleep_ms(5)\n\
                   \x20   root.cancel()\n\
                   }\n\
                   fn main() {\n\
                   \x20   out := Channel[bool]()\n\
                   \x20   n := 20\n\
                   \x20   for i in 0..n {\n\
                   \x20       root := cancel.manual()\n\
                   \x20       kid := root.derive()\n\
                   \x20       parallel {\n\
                   \x20           spawn waiter(kid, out)\n\
                   \x20           spawn canceller(root)\n\
                   \x20       }\n\
                   \x20   }\n\
                   \x20   seen := 0\n\
                   \x20   for _ in 0..n {\n\
                   \x20       out.recv()\n\
                   \x20       seen = seen + 1\n\
                   \x20   }\n\
                   \x20   print(seen)\n\
                   }\n\
                   main()\n";
    let (out, _e, res, _c) = run_parallel_watchdog(src);
    assert!(
        res.is_ok(),
        "a far-side derive must be reached by a near-side cancel: {res:?}"
    );
    assert_eq!(
        out, "20\n",
        "every far-side grandchild must be woken by the near-side root cancel"
    );
}

/// C-ABI FFI golden: the `extern "lib"` block calls
/// `cos`/`sqrt` (libm) and `strlen` (libc) via dlopen+libffi on the VM, byte-matches `.expected`.
/// Runs wherever the `libc`/`libm` aliases resolve; otherwise prints a SKIP line naming the reason.
#[test]
fn golden_ffi_chz_via_run_file() {
    if let Some(why) = crate::native::cffi::platform_c_library_missing() {
        eprintln!("SKIP golden_ffi_chz_via_run_file: {why}");
        return;
    }
    let path = fixture("examples/ffi/ffi.chz");
    let expected = std::fs::read_to_string(fixture("examples/ffi/ffi.expected")).unwrap();
    let (out, _err, res, _) = run_file(&path);
    assert!(res.is_ok(), "{res:?}");
    assert_eq!(out, expected);
}

/// C-ABI opaque `ptr` handle golden: the `extern "lib"`
/// block opens a libc `FILE*` (`fopen -> ptr`), hands the handle back to `fclose`, and detects a
/// NULL handle via `std.ffi.is_null` / `== std.ffi.null()`. Byte-matches `.expected`.
/// Runs wherever the `libc`/`libm` aliases resolve; otherwise prints a SKIP line naming the reason.
#[test]
fn golden_ffi_ptr_chz_via_run_file() {
    if let Some(why) = crate::native::cffi::platform_c_library_missing() {
        eprintln!("SKIP golden_ffi_ptr_chz_via_run_file: {why}");
        return;
    }
    let path = fixture("tests/golden/ffi/ffi_ptr.chz");
    let expected = std::fs::read_to_string(fixture("tests/golden/ffi/ffi_ptr.expected")).unwrap();
    let (out, _err, res, _) = run_file(&path);
    assert!(res.is_ok(), "{res:?}");
    assert_eq!(out, expected);
}

/// C struct BY VALUE golden: the `extern "lib"`
/// block binds `div_t div(int, int)` — a libc fn taking two scalars and returning a small POD
/// struct BY VALUE — to a Chezzi `struct DivT{quot, rem}`. `div(17, 5) == {3, 2}` (pure, always
/// present). Byte-matches `.expected`. No task is spawned here; the returned
/// `NativeRet::Struct` is a plain heap struct that crosses a spawn by handle like any other. Runs
/// wherever the `libc`/`libm` aliases resolve;
/// otherwise prints a SKIP line naming the reason.
#[test]
fn golden_ffi_struct_chz_via_run_file() {
    if let Some(why) = crate::native::cffi::platform_c_library_missing() {
        eprintln!("SKIP golden_ffi_struct_chz_via_run_file: {why}");
        return;
    }
    let path = fixture("examples/ffi/ffi_struct.chz");
    let expected = std::fs::read_to_string(fixture("examples/ffi/ffi_struct.expected")).unwrap();
    let (out, _err, res, _) = run_file(&path);
    assert!(res.is_ok(), "{res:?}");
    assert_eq!(out, expected);
}

/// CAPSTONE C-buffer FFI golden: sort a Chezzi list
/// with libc `qsort`, composing `ffi.alloc` + `store_int64_at` + a Chezzi `qsort` comparator
/// callback (`load_int64` both `const void*` sides) + `load_int64_at` read-back + `defer ffi.free`.
/// The marquee proof that callbacks + deref + alloc all compose. Byte-matches `.expected`. Runs
/// wherever the `libc`/`libm` aliases resolve, otherwise prints a SKIP line naming the reason; the
/// fixed 8-byte int64 stride matches the comparator on every LP64 unix.
#[test]
fn golden_ffi_qsort_chz_via_run_file() {
    if let Some(why) = crate::native::cffi::platform_c_library_missing() {
        eprintln!("SKIP golden_ffi_qsort_chz_via_run_file: {why}");
        return;
    }
    let path = fixture("examples/ffi/ffi_qsort.chz");
    let expected = std::fs::read_to_string(fixture("examples/ffi/ffi_qsort.expected")).unwrap();
    let (out, _err, res, _) = run_file(&path);
    assert!(res.is_ok(), "{res:?}");
    assert_eq!(out, expected);
}

/// C-ABI deeper `str` returns golden: `strdup -> owned_str`
/// (owned `char*` copied into a Chezzi `str` AND freed) and `getenv -> str?` (NULL → `None`). Byte-
/// matches `.expected`. Runs wherever the `libc`/`libm` aliases resolve; otherwise prints a SKIP
/// line naming the reason.
#[test]
fn golden_ffi_str_chz_via_run_file() {
    if let Some(why) = crate::native::cffi::platform_c_library_missing() {
        eprintln!("SKIP golden_ffi_str_chz_via_run_file: {why}");
        return;
    }
    let path = fixture("tests/golden/ffi/ffi_str.chz");
    let expected = std::fs::read_to_string(fixture("tests/golden/ffi/ffi_str.expected")).unwrap();
    let (out, _err, res, _) = run_file(&path);
    assert!(res.is_ok(), "{res:?}");
    assert_eq!(out, expected);
}

/// C-ABI fixed-width integer marshalling golden: `atoi
/// -> int32` (sign-extend), `htonl(uint32) -> uint32` (zero-extend, high-bit positive), `abs(int8)
/// -> int8` (signed round-trip + an explicit `cast_int8` wrap). Byte-matches `.expected`. Runs
/// wherever the `libc`/`libm` aliases resolve; otherwise prints a SKIP line naming the reason.
// The example's `htonl` lines encode little-endian oracles, so the golden skips at runtime on a
// big-endian host instead of `#[cfg]`-gating.
#[test]
fn golden_ffi_int_chz_via_run_file() {
    if let Some(why) = crate::native::cffi::platform_c_library_missing() {
        eprintln!("SKIP golden_ffi_int_chz_via_run_file: {why}");
        return;
    }
    if cfg!(target_endian = "big") {
        eprintln!(
            "SKIP golden_ffi_int_chz_via_run_file: the example's htonl oracles are little-endian"
        );
        return;
    }
    let path = fixture("tests/golden/ffi/ffi_int.chz");
    let expected = std::fs::read_to_string(fixture("tests/golden/ffi/ffi_int.expected")).unwrap();
    let (out, _err, res, _) = run_file(&path);
    assert!(res.is_ok(), "{res:?}");
    assert_eq!(out, expected);
}

/// std.flag: `--name value` + `--count=3` `=`-form + a trailing positional.
#[test]
fn flag_parse_value_and_eq_form_parity() {
    let out = golden_entry(
        "import std.flag\n\
         fs := flag.new()\n\
         name := fs.str(\"name\", \"def\", \"the name\")\n\
         count := fs.int(\"count\", 0, \"how many\")\n\
         match fs.parse([\"--name\", \"alice\", \"--count=3\", \"pos1\"]) {\n\
         \x20   ?p {\n\
         \x20       print(name.value)\n\
         \x20       print(count.value)\n\
         \x20       print(p[0])\n\
         \x20   }\n\
         \x20   !e {\n\
         \x20       print(e.error())\n\
         \x20   }\n\
         }\n",
    );
    assert_eq!(out, "alice\n3\npos1\n");
}

/// std.flag: bool-as-presence + the `--` terminator makes later dash tokens positional.
#[test]
fn flag_bool_presence_and_terminator_parity() {
    let out = golden_entry(
        "import std.flag\n\
         fs := flag.new()\n\
         verbose := fs.bool(\"verbose\", false, \"v\")\n\
         match fs.parse([\"--verbose\", \"--\", \"--notaflag\", \"x\"]) {\n\
         \x20   ?p {\n\
         \x20       print(verbose.value)\n\
         \x20       print(\" \".join(fs.positionals()))\n\
         \x20   }\n\
         \x20   !e {\n\
         \x20       print(e.error())\n\
         \x20   }\n\
         }\n",
    );
    assert_eq!(out, "true\n--notaflag x\n");
}

/// std.flag: unknown flag / missing value / non-int are clean `Err`, never a fault.
#[test]
fn flag_error_paths_parity() {
    let unknown = golden_entry(
        "import std.flag\n\
         fs := flag.new()\n\
         match fs.parse([\"--nope\"]) {\n\
         \x20   ?p: print(\"ok\")\n\
         \x20   !e: print(e.error())\n\
         }\n",
    );
    assert_eq!(unknown, "unknown flag --nope\n");

    let missing = golden_entry(
        "import std.flag\n\
         fs := flag.new()\n\
         _ := fs.str(\"name\", \"\", \"n\")\n\
         match fs.parse([\"--name\"]) {\n\
         \x20   ?p: print(\"ok\")\n\
         \x20   !e: print(e.error())\n\
         }\n",
    );
    assert_eq!(missing, "flag --name: missing value\n");

    let badint = golden_entry(
        "import std.flag\n\
         fs := flag.new()\n\
         _ := fs.int(\"count\", 0, \"c\")\n\
         match fs.parse([\"--count\", \"abc\"]) {\n\
         \x20   ?p: print(\"ok\")\n\
         \x20   !e: print(\"errored\")\n\
         }\n",
    );
    assert_eq!(badint, "errored\n");
}

/// std.flag: `usage()` is a byte-exact multi-line string in REGISTRATION order (parity-safe).
#[test]
fn flag_usage_deterministic_parity() {
    let out = golden_entry(
        "import std.flag\n\
         fs := flag.new()\n\
         _ := fs.str(\"name\", \"def\", \"the name\")\n\
         _ := fs.bool(\"verbose\", false, \"be loud\")\n\
         _ := fs.int(\"count\", 5, \"how many\")\n\
         print(fs.usage())\n",
    );
    assert_eq!(
        out,
        "  --name (str) default=def: the name\n  \
         --verbose (bool) default=false: be loud\n  \
         --count (int) default=5: how many\n"
    );
}

/// std.log golden: `examples/stdlib/log_demo.chz` exercises gating, all 4 level formats, set_level, an
/// injectable prefix, the pure `format_line`, and stderr-default + stdout target in one program.
/// Log lines land on STDERR, so `.expected` pins the STDERR stream; discrimination asserts prove the
/// stream routing against both streams.
#[test]
fn golden_log_demo_via_run_file() {
    let path = fixture("examples/stdlib/log_demo.chz");
    let expected = std::fs::read_to_string(fixture("examples/stdlib/log_demo.expected")).unwrap();
    let (out, err, res, _) = run_file(&path);
    assert!(res.is_ok(), "{res:?}");
    assert_eq!(err, expected); // the pinned STDERR stream
    // Discrimination: the pure format_line + the stdout-target logger land on STDOUT, the default
    // (stderr) logger's messages do NOT — and vice versa.
    assert!(out.contains("WARN pure") && out.contains("INFO stdout-line"));
    assert!(!out.contains("served") && !err.contains("stdout-line"));
}

/// `iter.reduce` has no seed, so an empty list has no accumulator to start from. It used to leak the
/// std module's own internal index error (`index 0 out of bounds (len 0)` at a std/iter.chz line
/// number) — an implementation detail, and a confusing one, since the user never wrote that index.
/// It faults with a named, user-facing message instead (Python: `TypeError: reduce() of empty
/// iterable with no initial value`). Still an ordinary recoverable fault, never a host panic.
#[test]
fn reduce_empty_list_faults_with_named_message() {
    let src = "import std.iter as iter\ne: List[int] = []\nprint(iter.reduce(e, fn(a: int, b: int) -> int: a + b))\n";
    // Faults identically (`golden_entry_fault` asserts against a literal expectation).
    let e = golden_entry_fault(src);
    assert!(
        e.contains("reduce: empty list with no initial value"),
        "the message names the fn and the cause: {e}"
    );
    assert!(
        !e.contains("index 0 out of bounds"),
        "the std module's internal index error must not leak: {e}"
    );
}

#[test]
fn reduce_empty_is_recoverable_and_nonempty_still_works() {
    // The fault is catchable by `recover` (not a host panic), and the BOUNDARY — an ordinary
    // non-empty reduce — is unaffected.
    let src = r#"
import std.iter as iter

fn main() {
    e: List[int] = []
    r := recover {
        iter.reduce(e, fn(a: int, b: int) -> int: a + b)
    }
    match r {
        ?v: print("no fault {v}")
        !err: print("caught: {err.error()}")
    }
    print(iter.reduce([1, 2, 3], fn(a: int, b: int) -> int: a + b))
    print(iter.reduce([7], fn(a: int, b: int) -> int: a + b))
}
main()
"#;
    let out = golden_entry(src);
    assert!(
        out.contains("caught: reduce: empty list with no initial value"),
        "{out:?}"
    );
    assert!(
        out.ends_with("6\n7\n"),
        "non-empty reduce unaffected: {out:?}"
    );
}

// --- lazy iterator adapters (gaps §3) — count/repeat/cycle/chain/take/map/filter ---
// Each RUNS inline source through the graph path via golden_entry against a literal stdout. The
// count+take test is the laziness canary: an infinite
// source pulled through a finite prefix MUST terminate — if it hangs, laziness broke.

#[test]
fn test_lazy_count_take_terminates() {
    // Infinite count() → take prefix of 5. Must terminate.
    let out = golden_entry(
        "import std.iter\nfn main() {\n  out:=[]\n  for x in iter.take(iter.count(), 5): out.push(x)\n  print(out)\n}\nmain()\n",
    );
    assert_eq!(out, "[0, 1, 2, 3, 4]\n");
    // count(start, step) arithmetic + stop<=0 = empty.
    let out2 = golden_entry(
        "import std.iter\nfn main() {\n  a:=[]\n  for x in iter.take(iter.count(10, 3), 4): a.push(x)\n  b:=[]\n  for x in iter.take(iter.count(), 0): b.push(x)\n  print(a)\n  print(b)\n}\nmain()\n",
    );
    assert_eq!(out2, "[10, 13, 16, 19]\n[]\n");
}

#[test]
fn test_lazy_take_consumes_exactly_n() {
    // take pulls EXACTLY `n` from a shared live source (CPython itertools.islice contract), not
    // stop+1. Slice 3 off a live count(), then slice 2 more off the SAME generator: exact ⇒ [0,1,2]
    // then [3,4]; over-consuming by one would leave the source at 4 ⇒ [4,5].
    let out = golden_entry(
        "import std.iter\nfn main() {\n  g:=iter.count()\n  a:=[]\n  for x in iter.take(g, 3): a.push(x)\n  b:=[]\n  for x in iter.take(g, 2): b.push(x)\n  print(a)\n  print(b)\n}\nmain()\n",
    );
    assert_eq!(out, "[0, 1, 2]\n[3, 4]\n");
}

// `str.count` with an EMPTY substring matches Python/Go (`len(s)+1`), not 0 (the old guard drifted
// from both ancestors + from its own sibling `index_of(s,"")==0`) — this pins the corrected value.
#[test]
fn string_count_empty_substring_matches_python() {
    let out = golden_entry(
        "fn main() {\n  print(\"abc\".count(\"\"))\n  print(\"hello\".count(\"\"))\n  print(\"\".count(\"\"))\n  print(\"abc\".count(\"b\"))\n}\nmain()\n",
    );
    // Python: "abc".count("")==4, "hello".count("")==6, "".count("")==1, "abc".count("b")==1.
    assert_eq!(out, "4\n6\n1\n1\n");
}

#[test]
fn test_lazy_repeat() {
    let out = golden_entry(
        "import std.iter\nfn main() {\n  a:=[]\n  for x in iter.take(iter.repeat(7), 3): a.push(x)\n  b:=[]\n  for x in iter.repeat(9, 2): b.push(x)\n  print(a)\n  print(b)\n}\nmain()\n",
    );
    assert_eq!(out, "[7, 7, 7]\n[9, 9]\n");
}

#[test]
fn test_lazy_cycle_and_empty() {
    let out = golden_entry(
        "import std.iter\nfn main() {\n  a:=[]\n  for x in iter.take(iter.cycle([1,2,3]), 7): a.push(x)\n  b:=[]\n  e: List[int]=[]\n  for x in iter.cycle(e): b.push(x)\n  print(a)\n  print(b)\n}\nmain()\n",
    );
    // cycle of empty list terminates to [] (not an infinite spin).
    assert_eq!(out, "[1, 2, 3, 1, 2, 3, 1]\n[]\n");
}

#[test]
fn test_lazy_chain_order() {
    let out = golden_entry(
        "import std.iter\nfn main() {\n  out:=[]\n  for x in iter.chain([1,2],[3,4]): out.push(x)\n  print(out)\n}\nmain()\n",
    );
    assert_eq!(out, "[1, 2, 3, 4]\n");
}

#[test]
fn test_lazy_map_filter_compose() {
    // Lazy map/filter over an infinite count(), sliced — must compose and terminate.
    let out = golden_entry(
        "import std.iter\nfn double(x:int)->int { return x*2 }\nfn is_even(x:int)->bool { return x%2==0 }\nfn main() {\n  a:=[]\n  for x in iter.take(iter.map(iter.count(1), double), 4): a.push(x)\n  b:=[]\n  for x in iter.take(iter.filter(iter.count(), is_even), 3): b.push(x)\n  print(a)\n  print(b)\n}\nmain()\n",
    );
    assert_eq!(out, "[2, 4, 6, 8]\n[0, 2, 4]\n");
}

/// M8+ golden: `tests/golden/stdlib/fs_mutations.chz` — the std.fs mutation surface (mkdir/append/rename/
/// copy/remove_file/remove_dir) as a self-cleaning round-trip. The script writes into the
/// gitignored `tests/.fs_scratch` and tears it down; the test pre/post-removes the scratch so a
/// prior crash cannot poison the run, and asserts byte-identical stdout against a literal golden.
#[test]
fn golden_fs_mutations_via_run_file() {
    // Serialize against the other fs golden: both write the single fixed tests/.fs_scratch.
    let _g = crate::native::fs::FS_SCRATCH_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let scratch = fixture("tests/.fs_scratch");
    let _ = std::fs::remove_dir_all(&scratch); // guard against a stale dir from a crashed run
    let path = fixture("tests/golden/stdlib/fs_mutations.chz");
    let expected =
        std::fs::read_to_string(fixture("tests/golden/stdlib/fs_mutations.expected")).unwrap();
    let (out, _err, res, _) = run_file(&path);
    assert!(res.is_ok(), "{res:?}");
    assert_eq!(out, expected);
    // The round-trip removes its own scratch; assert nothing leaked into the working tree.
    assert!(
        !scratch.exists(),
        "fs_mutations.chz left tests/.fs_scratch behind"
    );
    let _ = std::fs::remove_dir_all(&scratch);
}

/// Runtime stack trace: a faulting nested call reports the error line + the call chain (innermost
/// first) with each call's line, and its formatted rendering matches a literal golden — never a
/// SECOND run of the same file: there is one engine, so diffing two traces proves nothing.
#[test]
fn stack_trace_reports_call_chain() {
    let path = fixture("tests/golden/syntax/stack_trace.chz");
    let (_out, _err, res, _) = run_file(&path);
    let e = res.expect_err("program should fault");
    assert_eq!(e.message, "division by zero");
    let names: Vec<&str> = e.trace.iter().map(|f| f.function.as_str()).collect();
    assert_eq!(names, vec!["divide", "compute", "main"]);
    // Call-site lines, innermost first.
    let lines: Vec<u32> = e.trace.iter().map(|f| f.span.line).collect();
    assert_eq!(lines, vec![16, 20, 23]);
    // The rendered trace names each file relative to the working directory, so its literal golden
    // is `tests/golden/syntax/stack_trace.expected`, which `tests/examples_golden.rs` runs from the repo root.
}

/// W13-20: a fault raised inside a generator's body, driven by a `for` loop in an OUTER function,
/// must report the FULL call chain (generator frames AND driver frames), not just one side. The
/// generator's body frame runs on the driver's frame stack (`Vm::gen_resume`), so one capture
/// holds both.
#[test]
fn generator_fault_trace_includes_driver_frames() {
    let src = "fn h() -> int {\n    xs: List[int] = []\n    return xs[3]\n}\nfn g() -> Iterator[int] {\n    yield h()\n}\nfn drive() {\n    for x in g() {\n        print(x)\n    }\n}\nfn main() {\n    drive()\n}\nmain()\n";
    let dir = std::env::temp_dir().join("chezzi_gen_trace_test");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("u02.chz");
    std::fs::write(&path, src).unwrap();
    let (_out, _err, res, _) = run_file(&path);
    let e = res.expect_err("program should fault");
    assert_eq!(e.message, "index 3 out of bounds (len 0)");
    let names: Vec<&str> = e.trace.iter().map(|f| f.function.as_str()).collect();
    assert_eq!(names, vec!["h", "g", "drive", "main"]);
}

/// W14-35c: a suspended generator's body frame reports the resume that FAULTED, not the first
/// `.next()` that drove it. Here `g.next()` (line 10) is the first resume and `List(g)` (line 11)
/// the faulting one; CPython's traceback names line 11.
#[test]
fn generator_fault_trace_names_the_faulting_drain_site() {
    let src = "fn inner() -> Iterator[int] {\n    yield 1\n    xs := [1]\n    yield xs[5]\n}\nfn outer() -> Iterator[int] {\n    for v in inner() {\n        yield v * 2\n    }\n}\nfn main() {\n    g := outer()\n    print(g.next())\n    print(List.from_iter(g))\n}\nmain()\n";
    let dir = std::env::temp_dir().join("chezzi_gen_trace_test");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("gf2.chz");
    std::fs::write(&path, src).unwrap();
    let (_out, _err, res, _) = run_file(&path);
    let e = res.expect_err("program should fault");
    assert_eq!(e.message, "index 5 out of bounds (len 1)");
    let line_of = |name: &str| {
        e.trace
            .iter()
            .find(|f| f.function == name)
            .unwrap_or_else(|| panic!("no frame named {name}: {:?}", e.trace))
            .span
            .line
    };
    assert_eq!(
        line_of("outer"),
        14,
        "outer is called at the faulting List.from_iter(g)"
    );
    assert_eq!(line_of("inner"), 7, "inner is driven by outer's for loop");
}

/// W14-35c: a `T.from_iter(g)` drain resumes `g` once per item; a fault on a later resume still
/// names the `from_iter` call (line 6), not the `yield` the body last stopped at.
#[test]
fn generator_fault_trace_names_from_iter_on_a_later_resume() {
    for ty in ["List", "Set"] {
        let src = format!(
            "fn g() -> Iterator[int] {{\n    yield 1\n    yield 2\n    x := [1][4]\n}}\nfn main() {{\n    s := {ty}.from_iter(g())\n    print(s)\n}}\nmain()\n"
        );
        let dir = std::env::temp_dir().join("chezzi_gen_trace_test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("drain_{ty}.chz"));
        std::fs::write(&path, src).unwrap();
        let (_out, _err, res, _) = run_file(&path);
        let e = res.expect_err("program should fault");
        let g = e
            .trace
            .iter()
            .find(|f| f.function == "g")
            .unwrap_or_else(|| panic!("no frame named g: {:?}", e.trace));
        assert_eq!(g.span.line, 7, "{ty}.from_iter: g is called at the drain");
    }
}

/// W13-20: the other half of the merge-guard bug — a `for` loop driving the generator directly in
/// `main` must keep `main`'s own frame instead of losing it to the generator's frames.
#[test]
fn generator_fault_trace_keeps_the_driver_when_main_drives() {
    let src = "fn h() -> int {\n    xs: List[int] = []\n    return xs[3]\n}\nfn g() -> Iterator[int] {\n    yield h()\n}\nfn main() {\n    for x in g() {\n        print(x)\n    }\n}\nmain()\n";
    let dir = std::env::temp_dir().join("chezzi_gen_trace_test");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("y18.chz");
    std::fs::write(&path, src).unwrap();
    let (_out, _err, res, _) = run_file(&path);
    let e = res.expect_err("program should fault");
    assert_eq!(e.message, "index 3 out of bounds (len 0)");
    let names: Vec<&str> = e.trace.iter().map(|f| f.function.as_str()).collect();
    assert_eq!(names, vec!["h", "g", "main"]);
}

/// W13-20: the explicit `.next()` driver path (`src/vm/call.rs`) must merge the same way as the
/// `for`-loop driver path (`src/vm/stmt.rs`).
#[test]
fn generator_fault_trace_includes_driver_frames_for_explicit_next() {
    let src = "fn h() -> int {\n    xs: List[int] = []\n    return xs[3]\n}\nfn g() -> Iterator[int] {\n    yield h()\n}\nfn drive() {\n    it := g()\n    print(it.next())\n}\nfn main() {\n    drive()\n}\nmain()\n";
    let dir = std::env::temp_dir().join("chezzi_gen_trace_test");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("u09.chz");
    std::fs::write(&path, src).unwrap();
    let (_out, _err, res, _) = run_file(&path);
    let e = res.expect_err("program should fault");
    assert_eq!(e.message, "index 3 out of bounds (len 0)");
    let names: Vec<&str> = e.trace.iter().map(|f| f.function.as_str()).collect();
    assert_eq!(names, vec!["h", "g", "drive", "main"]);
}

/// W13-20: a generator driving another generator must report every frame in the chain.
#[test]
fn nested_generator_fault_trace_lists_every_frame() {
    let src = "fn h() -> int {\n    xs: List[int] = []\n    return xs[3]\n}\nfn inner() -> Iterator[int] {\n    yield h()\n}\nfn outer() -> Iterator[int] {\n    for v in inner() {\n        yield v\n    }\n}\nfn drive() {\n    for x in outer() {\n        print(x)\n    }\n}\nfn main() {\n    drive()\n}\nmain()\n";
    let dir = std::env::temp_dir().join("chezzi_gen_trace_test");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("nested.chz");
    std::fs::write(&path, src).unwrap();
    let (_out, _err, res, _) = run_file(&path);
    let e = res.expect_err("program should fault");
    assert_eq!(e.message, "index 3 out of bounds (len 0)");
    let names: Vec<&str> = e.trace.iter().map(|f| f.function.as_str()).collect();
    assert_eq!(names, vec!["h", "inner", "outer", "drive", "main"]);
}

/// W13-20 guard: a generator fault CAUGHT by the driver's own `recover` must not leave a stale
/// prefix behind to decorate a later, unrelated fault.
#[test]
fn a_generator_fault_caught_by_the_driver_leaves_no_frames_behind() {
    let src = "fn h() -> int {\n    xs: List[int] = []\n    return xs[3]\n}\nfn g() -> Iterator[int] {\n    yield h()\n}\nfn drive() -> int {\n    r := recover {\n        for x in g() {\n            print(x)\n        }\n    }\n    print(\"caught\")\n    ys: List[int] = []\n    return ys[7]\n}\nfn main() {\n    print(drive())\n}\nmain()\n";
    let dir = std::env::temp_dir().join("chezzi_gen_trace_test");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("caught.chz");
    std::fs::write(&path, src).unwrap();
    let (_out, _err, res, _) = run_file(&path);
    let e = res.expect_err("program should fault");
    assert_eq!(e.message, "index 7 out of bounds (len 0)");
    let names: Vec<&str> = e.trace.iter().map(|f| f.function.as_str()).collect();
    assert_eq!(names, vec!["drive", "main"]);
}

/// W13-20 guard: a generator fault raised by a DEFERRED `.next()` call, during an unwind a
/// `recover` catches, must not leave its trace latched for a later, unrelated fault to pick up.
/// The unwind's `defer` drain (`Vm::drain_then`) runs the deferred `.next()`, whose fault captures
/// its own trace; it must be cleared when the OUTER fault is caught instead.
#[test]
fn a_deferred_generator_fault_does_not_leak_its_prefix_to_a_later_fault() {
    let src = "fn h() -> int {\n    xs: List[int] = []\n    return xs[3]\n}\nfn g() -> Iterator[int] {\n    yield h()\n}\nfn f() {\n    it := g()\n    defer it.next()\n    ys: List[int] = []\n    print(ys[5])\n}\nfn main() {\n    r := recover {\n        f()\n    }\n    print(\"caught\")\n    zs: List[int] = []\n    print(zs[9])\n}\nmain()\n";
    let dir = std::env::temp_dir().join("chezzi_gen_trace_test");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("deferred_leak.chz");
    std::fs::write(&path, src).unwrap();
    let (_out, _err, res, _) = run_file(&path);
    let e = res.expect_err("program should fault");
    assert_eq!(e.message, "index 9 out of bounds (len 0)");
    let names: Vec<&str> = e.trace.iter().map(|f| f.function.as_str()).collect();
    assert_eq!(names, vec!["main"]);
}

/// Review finding (2026-09-15): the prior fix closed the leak only for a `defer it.next()` OUTSIDE
/// the `recover` block. A `defer it.next()` DIRECTLY INSIDE the `recover` block still leaked: the
/// clear used to run BEFORE the recover block's own defer drain (now `DrainCont::Catch`), so a deferred generator fault drained AFTER the clear set the prefix again and it
/// survived to decorate the next uncaught fault.
#[test]
fn a_defer_inside_the_recover_block_does_not_leak_its_prefix_to_a_later_fault() {
    let src = "fn h() -> int {\n    xs: List[int] = []\n    return xs[3]\n}\nfn g() -> Iterator[int] {\n    yield h()\n}\nfn main() {\n    it := g()\n    r := recover {\n        defer it.next()\n        ys: List[int] = []\n        print(ys[5])\n    }\n    print(\"caught\")\n    zs: List[int] = []\n    print(zs[9])\n}\nmain()\n";
    let dir = std::env::temp_dir().join("chezzi_gen_trace_test");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("defer_in_recover_leak.chz");
    std::fs::write(&path, src).unwrap();
    let (_out, _err, res, _) = run_file(&path);
    let e = res.expect_err("program should fault");
    assert_eq!(e.message, "index 9 out of bounds (len 0)");
    let names: Vec<&str> = e.trace.iter().map(|f| f.function.as_str()).collect();
    assert_eq!(names, vec!["main"]);
}

/// Review finding (2026-09-15), the `?` catch path sibling: a recover-scoped `?` (`stmt.rs`'s
/// `do_try`, which drains the recover block's own defers at its own boundary) had NO clear site at
/// all — the same leak shape as the `recover`-catch path, one level lower.
#[test]
fn a_defer_inside_a_recover_scoped_question_mark_does_not_leak_its_prefix() {
    let src = "fn h() -> int {\n    xs: List[int] = []\n    return xs[3]\n}\nfn g() -> Iterator[int] {\n    yield h()\n}\nfn maybe() -> int!str {\n    return !\"boom\"\n}\nfn main() {\n    it := g()\n    r := recover {\n        defer it.next()\n        maybe()?\n    }\n    print(\"caught\")\n    zs: List[int] = []\n    print(zs[9])\n}\nmain()\n";
    let dir = std::env::temp_dir().join("chezzi_gen_trace_test");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("defer_in_question_mark_recover_leak.chz");
    std::fs::write(&path, src).unwrap();
    let (_out, _err, res, _) = run_file(&path);
    let e = res.expect_err("program should fault");
    assert_eq!(e.message, "index 9 out of bounds (len 0)");
    let names: Vec<&str> = e.trace.iter().map(|f| f.function.as_str()).collect();
    assert_eq!(names, vec!["main"]);
}

/// The same leak through a HOF callback (base `97012a20` printed `at h / at k / at main` for the
/// later fault): a recover-block `defer [1].map(k)` whose `k` faults captures a trace in its own
/// nested loop, and both catch paths (a fault, a `?`) discard it after their drains.
#[test]
fn a_recover_block_defer_callback_fault_does_not_leak_its_trace() {
    for (tag, body) in [
        ("fault", "ys: List[int] = []\n        print(ys[5])"),
        ("try", "maybe()?"),
    ] {
        let src = format!(
            "fn h() -> int {{\n    xs: List[int] = []\n    return xs[3]\n}}\nfn k(x: int) -> int {{\n    return h()\n}}\nfn maybe() -> int!str {{\n    return !\"boom\"\n}}\nfn main() {{\n    r := recover {{\n        defer [1].map(k)\n        {body}\n    }}\n    print(\"caught\")\n    zs: List[int] = []\n    print(zs[9])\n}}\nmain()\n"
        );
        let dir = std::env::temp_dir().join("chezzi_gen_trace_test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("defer_callback_leak_{tag}.chz"));
        std::fs::write(&path, src).unwrap();
        let (_out, _err, res, _) = run_file(&path);
        let e = res.expect_err("program should fault");
        assert_eq!(e.message, "index 9 out of bounds (len 0)", "{tag}");
        let names: Vec<&str> = e.trace.iter().map(|f| f.function.as_str()).collect();
        assert_eq!(names, vec!["main"], "{tag}");
    }
}

/// A fault a newer `recover` catches never replaces the trace of the outer fault still unwinding:
/// `X` unwinds `h`, and a `recover` in `h`'s `defer` catches a fault raised in each kind of call
/// (a plain call, the control, and each hook or callback run in a nested loop). `X` keeps `h` and
/// `main`, as with the plain call. Before the capture guard, the `hash` rows lost both.
#[test]
fn a_recover_in_an_unwinding_defer_keeps_the_outer_trace_for_every_call_kind() {
    let kinds = [
        ("call", "g()"),
        ("hash_map", "m: Map[P, int] = {}\n            m[P(1)] = 2"),
        ("hash_set", "s := {P(1)}\n            print(s)"),
        ("eq", "print(P(1) == P(2))"),
        ("list_eq", "print([P(1)] == [P(2)])"),
        ("str", "print(\"{P(1)}\")"),
        ("list_str", "print(\"{[P(1)]}\")"),
        ("hof", "print([1].map(k))"),
    ];
    for (tag, body) in kinds {
        let src = format!(
            "import Eq, Hashable from std.cmp\nimport Stringable from std.string\nstruct P(Eq, Hashable, Stringable) {{\n    x: int\n    fn hash(self) -> int {{\n        panic(\"inner\")\n    }}\n    fn eq(self, other: P) -> bool {{\n        panic(\"inner\")\n    }}\n    fn str(self) -> str {{\n        panic(\"inner\")\n    }}\n}}\nfn k(x: int) -> int {{\n    panic(\"inner\")\n}}\nfn g() {{\n    panic(\"inner\")\n}}\nfn h() {{\n    defer {{\n        r := recover {{\n            {body}\n        }}\n        print(r)\n    }}\n    panic(\"X\")\n}}\nfn main() {{\n    h()\n}}\nmain()\n"
        );
        let dir = std::env::temp_dir().join("chezzi_gen_trace_test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("recover_in_unwinding_defer_{tag}.chz"));
        std::fs::write(&path, src).unwrap();
        let (out, _err, res, _) = run_file(&path);
        let e = res.expect_err("program should fault");
        assert_eq!(out, "!inner\n", "{tag}");
        assert_eq!(e.message, "X", "{tag}");
        let names: Vec<&str> = e.trace.iter().map(|f| f.function.as_str()).collect();
        assert_eq!(names, vec!["h", "main"], "{tag}");
    }
}

/// Helper: write deep-infinite-recursion source to a temp file and return its path. The recursion
/// hits `MAX_CALL_DEPTH` → a `recursion limit exceeded` fault with a ~10_000-frame raw trace.
#[cfg(test)]
fn deep_recursion_fixture(tag: &str) -> std::path::PathBuf {
    let src = "fn rec(n: int) -> int {\n    return rec(n + 1)\n}\nfn main() {\n    print(rec(0))\n}\nmain()\n";
    let dir = std::env::temp_dir().join("chezzi_deep_recursion_trace_test");
    std::fs::create_dir_all(&dir).unwrap();
    // Unique per-test filename so concurrently-running tests never truncate each other's source
    // mid-read (a shared path would race: one test reads an empty/partial file → no fault).
    let path = dir.join(format!("rec_{tag}.chz"));
    std::fs::write(&path, src).unwrap();
    path
}

/// Gap #8: an infinite-recursion fault must NOT print one frame per call (~10_001 lines). The
/// renderer collapses consecutive identical frames into a `× N` form and caps the printed trace,
/// so the output stays a couple dozen lines while the raw captured trace is still ~10_000 frames.
#[test]
fn recursion_trace_is_bounded_and_collapsed() {
    let path = deep_recursion_fixture("bounded");
    let (_out, _err, res, _) = run_file(&path);
    let e = res.expect_err("deep recursion should fault");
    // Raw trace really is huge.
    assert!(
        e.trace.len() > 1000,
        "expected a deep raw trace, got {}",
        e.trace.len()
    );
    let fmt = format_trace(&e);
    let nlines = fmt.lines().count();
    assert!(
        nlines < 30,
        "trace should be bounded, got {nlines} lines:\n{fmt}"
    );
    // Collapse marker present (the `× N more identical frames` run elision).
    assert!(
        fmt.contains("identical frames"),
        "expected a collapse marker, got:\n{fmt}"
    );
    // Innermost frame still visible.
    assert!(
        fmt.contains("at rec (called at"),
        "innermost frame must be shown, got:\n{fmt}"
    );
    // Outermost frame (main) still visible.
    assert!(
        fmt.contains("at main (called at"),
        "outermost frame must be shown, got:\n{fmt}"
    );
}

/// Gap #8: the bounded/collapsed trace of a deep recursion is the same on a second run (a
/// stability check: the two runs are compared on purpose).
#[test]
fn recursion_trace_is_stable_across_runs() {
    let path = deep_recursion_fixture("parity");
    let (_o, _e, res, _) = run_file(&path);
    let e = res.expect_err("deep recursion should fault");
    let vm_fmt = format_trace(&e);
    let (_o2, _e2, ip_res, _) = run_file(&path);
    let ie = ip_res.expect_err("deep recursion should fault");
    let ip_fmt = format_trace(&ie);
    assert_eq!(
        vm_fmt, ip_fmt,
        "two runs must produce the same bounded/collapsed trace"
    );
}

/// Build a synthetic `RunError` for a hand-rolled trace (no real run, no real `Program` — `files`
/// is empty, so `format_trace` falls back to the historical `line N, col M` form for every span).
#[cfg(test)]
fn synthetic_run_error(message: &str, span: Span, trace: Vec<TraceFrame>) -> RunError {
    RunError {
        blocked: Vec::new(),
        message: message.to_string(),
        span,
        trace,
        files: Vec::new(),
    }
}

/// Gap #8 cap path: a deep chain of DISTINCT-named frames (no collapse possible) is still bounded
/// by the head/tail cap with a `frames elided` marker.
#[test]
fn format_trace_caps_distinct_name_chain() {
    let span = Span::RUNTIME;
    let trace: Vec<TraceFrame> = (0..50)
        .map(|n| TraceFrame {
            function: format!("f{n}"),
            span,
        })
        .collect();
    let vm_fmt = format_trace(&synthetic_run_error("boom", span, trace));
    let nlines = vm_fmt.lines().count();
    // 1 header + 10 head + 1 elision marker + 10 tail = 22.
    assert_eq!(nlines, 22, "got:\n{vm_fmt}");
    assert!(vm_fmt.contains("frames elided"), "got:\n{vm_fmt}");
    assert!(vm_fmt.contains("at f0 (called at"), "head, got:\n{vm_fmt}");
    assert!(vm_fmt.contains("at f49 (called at"), "tail, got:\n{vm_fmt}");
    // No collapse marker — all names distinct.
    assert!(!vm_fmt.contains("identical frames"), "got:\n{vm_fmt}");
}

/// Gap #8 cap boundary: with many short same-name runs the collapse emits `× N` markers; the cap
/// must never split a marker from its `at` line (markers stay inside their entry). Every `× N`
/// line must be immediately preceded by its `at` line, head and tail alike.
#[test]
fn format_trace_cap_never_orphans_collapse_marker() {
    let span = Span::RUNTIME;
    // 25 names × 2 consecutive frames each → 25 collapsed entries (each an `at` line + `× 1`
    // marker), > TRACE_HEAD + TRACE_TAIL so the cap fires across marker-bearing entries.
    let trace: Vec<TraceFrame> = (0..25)
        .flat_map(|n| {
            let f = format!("g{n}");
            [
                TraceFrame {
                    function: f.clone(),
                    span,
                },
                TraceFrame { function: f, span },
            ]
        })
        .collect();
    let vm_fmt = format_trace(&synthetic_run_error("boom", span, trace));
    let lines: Vec<&str> = vm_fmt.lines().collect();
    assert!(
        vm_fmt.contains("frames elided"),
        "cap must fire, got:\n{vm_fmt}"
    );
    for (i, line) in lines.iter().enumerate() {
        if line.trim_start().starts_with("… (×") {
            let prev = lines.get(i - 1).copied().unwrap_or("");
            assert!(
                prev.trim_start().starts_with("at "),
                "orphaned collapse marker at line {i}; prev={prev:?}\n{vm_fmt}"
            );
        }
    }
}

/// A `recover`-caught fault leaves no stale frames: a *later* uncaught fault's trace shows only
/// its own chain, not the recovered call.
#[test]
fn recovered_fault_does_not_pollute_later_trace() {
    let src = "fn boom() -> int {\n    return 1 / 0\n}\nfn safe() -> int {\n    r := recover {\n        boom()\n    }\n    return 7\n}\nfn deeper() -> int {\n    xs := [1, 2]\n    return xs[9]\n}\nfn main() {\n    print(safe())\n    print(deeper())\n}\nmain()\n";
    let dir = std::env::temp_dir().join("chezzi_recover_trace_test");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("rt.chz");
    std::fs::write(&path, src).unwrap();
    let (_o, _e, res, _) = run_file(&path);
    let e = res.expect_err("should fault");
    let names: Vec<&str> = e.trace.iter().map(|f| f.function.as_str()).collect();
    assert_eq!(
        names,
        vec!["deeper", "main"],
        "no stale 'boom'/'safe' frames"
    );
}

/// A `defer`red call that itself faults supersedes the original fault (Go semantics); the trace
/// must reflect the DEFERRED fault's chain (deeper, includes the deferred fn) —
/// not the original body fault's chain.
#[test]
fn deferred_fault_trace_supersedes() {
    let src = "fn boom() -> int {\n    return 1 / 0\n}\nfn worker() -> int {\n    defer boom()\n    xs := [1, 2]\n    return xs[9]\n}\nfn main() {\n    print(worker())\n}\nmain()\n";
    let dir = std::env::temp_dir().join("chezzi_defer_trace_test");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("dt.chz");
    std::fs::write(&path, src).unwrap();
    let (_o, _e, res, _) = run_file(&path);
    let e = res.expect_err("should fault");
    let vm_names: Vec<&str> = e.trace.iter().map(|f| f.function.as_str()).collect();
    assert_eq!(
        vm_names,
        vec!["boom", "worker", "main"],
        "deferred fault's chain"
    );
    let vm_fmt = format_trace(&e);
    // Stability check: a second run formats the same deferred-fault trace.
    let (_o2, _e2, ip_res, _) = run_file(&path);
    let ie = ip_res.expect_err("should fault");
    let ip_fmt = format_trace(&ie);
    assert_eq!(
        vm_fmt, ip_fmt,
        "two runs must agree on a deferred-fault trace"
    );
}

/// B4: an uncaught fault thrown from an `Executor.submit(...)` closure must print the SAME
/// backtrace frames as a plain nursery-task panic (the neighbor guard below).
///
/// TICKET-195 changed all three to the FAULTING party's frames: the job's `[boom, <closure>]`, the
/// child's `[boom, <spawned task>]`, at a join or at the exit drain alike (Go prints the panicking
/// goroutine's stack; CPython the job's traceback). TICKET-289 then moved a job's fault into its Task: a
/// job fault stays in its Task, so the Executor cells below assert a clean run.
#[test]
fn executor_task_fault_trace_matches() {
    let dir = std::env::temp_dir().join("chezzi_b4_executor_trace");
    std::fs::create_dir_all(&dir).unwrap();

    // Executor.submit path (TICKET-289): the job's fault is its Task's outcome. The run does not
    // fault and `t.get()` gives the message.
    let ex_src = "import Executor from std.concurrency.executor\nfn boom() {\n    panic(\"kaboom\")\n}\nfn main() {\n    ex := Executor.new(1)\n    t := ex.submit(fn(_): boom())\n    ex.shutdown()\n    match t.get() {\n        ?_: print(\"value\")\n        !e: print(\"task {e.error()}\")\n    }\n}\nmain()\n";
    let ex_path = dir.join("ex.chz");
    std::fs::write(&ex_path, ex_src).unwrap();
    let (so, _e, se, _) = run_file(&ex_path);
    se.expect("a job fault does not end the run");
    assert_eq!(so, "task kaboom\n", "the fault is in the Task");

    // Neighbor guard: a plain nursery-task panic (non-Executor) prints the child's frames too.
    let nu_src = "fn boom() {\n    panic(\"kaboom\")\n}\nfn main() {\n    parallel {\n        spawn: boom()\n    }\n}\nmain()\n";
    let nu_path = dir.join("nu.chz");
    std::fs::write(&nu_path, nu_src).unwrap();
    let (_o, _e, nse, _) = run_file(&nu_path);
    let nse = nse.expect_err("nursery should fault");
    let nse_names: Vec<&str> = nse.trace.iter().map(|f| f.function.as_str()).collect();
    assert_eq!(
        nse_names,
        vec!["boom", "<spawned task>"],
        "nursery trace == the child's"
    );

    // B4 review edge 1 (TICKET-289): IMPLICIT end-of-program drain (no `ex.shutdown()`). The drain
    // joins the executor and raises no job fault, so the run ends clean.
    let im_src = "import Executor from std.concurrency.executor\nfn boom() {\n    panic(\"kaboom\")\n}\nfn main() {\n    ex := Executor.new(1)\n    _ := ex.submit(fn(_): boom())\n}\nmain()\n";
    let im_path = dir.join("implicit.chz");
    std::fs::write(&im_path, im_src).unwrap();
    let (_o, _e, ise, _) = run_file(&im_path);
    ise.expect("the implicit drain raises no job fault");

    // B4 review edge 2 (TICKET-289): `defer ex.shutdown()` while `main` is unwinding from an outer
    // panic. The dropped job's fault stays in its Task, so `main`'s own fault is the report.
    let df_src = "import Executor from std.concurrency.executor\nfn boom() {\n    panic(\"kaboom\")\n}\nfn main() {\n    ex := Executor.new(1)\n    _ := ex.submit(fn(_): boom())\n    defer ex.shutdown()\n    panic(\"outer\")\n}\nmain()\n";
    let df_path = dir.join("defer_unwind.chz");
    std::fs::write(&df_path, df_src).unwrap();
    let (_o, _e, dse, _) = run_file(&df_path);
    let dse = dse.expect_err("defer-unwind should fault");
    assert_eq!(dse.message, "outer", "main's fault is the report");
    assert_eq!(
        (dse.span.line, dse.span.col),
        (9, 5),
        "the fault is at main's own `panic`"
    );
}

#[test]
fn golden_multi_file_project_via_vm() {
    let expected = std::fs::read_to_string(fixture("tests/fixtures/proj/main.expected")).unwrap();
    let (out, _err, res, _) = run_file(&fixture("tests/fixtures/proj/main.chz"));
    assert!(res.is_ok());
    assert_eq!(out, expected);
}

/// The M4.5 headline bug, now on the VM: an imported function reading its module's top-level
/// constant must resolve against *its own* module, not the caller — even when the caller
/// defines a same-named global with a different value.
#[test]
fn imported_fn_uses_home_globals() {
    let (out, _err, res, _) = run_file(&fixture("tests/fixtures/homeglobals/main.chz"));
    assert!(res.is_ok());
    assert_eq!(out, "from-lib\nfrom-main\n");
}

/// Whole multi-file project is byte-identical under GC stress.
#[test]
fn multi_file_identical_under_gc_stress() {
    // The fixture is small; run it under stress by routing through the entry graph manually.
    let expected = std::fs::read_to_string(fixture("tests/fixtures/proj/main.expected")).unwrap();
    let graph = crate::resolver::build_graph(&fixture("tests/fixtures/proj/main.chz")).unwrap();
    let program = crate::compiler::compile_graph(&graph).unwrap();
    let mut vm = Vm::new(Arc::new(program));
    vm.gc_stress = true;
    vm.run().unwrap();
    assert_eq!(captured(vm.out), expected);
}

// ----- map / dictionary parity (gap #5) -----

#[test]
fn map_missing_key_read_errors() {
    // A missing key is a runtime error.
    let src = "m := {\"a\": 1}\nprint(m[\"z\"])\n";
    assert_eq!(
        vm_outcome(src).unwrap_err(),
        "runtime error (line 2, col 7): key not found: 'z'",
        "for:\n{src}"
    );
    assert!(
        vm_outcome(src).unwrap_err().contains("key not found"),
        "{:?}",
        vm_outcome(src)
    );
}

#[test]
fn map_compound_assign_missing_key_errors() {
    // Compound on a missing key is an error (consistent with read-missing).
    let src = "m := {\"a\": 1}\nm[\"z\"] += 1\n";
    assert_eq!(
        vm_outcome(src).unwrap_err(),
        "runtime error (line 2, col 1): key not found: 'z'",
        "for:\n{src}"
    );
    assert!(
        vm_outcome(src).unwrap_err().contains("key not found"),
        "{:?}",
        vm_outcome(src)
    );
}
