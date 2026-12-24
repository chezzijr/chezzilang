//! VM golden tests: C FFI programs run end to end (callbacks, `ptr` returns into `str` args,
//! `ffi.load`/`store`, the C buffer layer). Split out of `src/native/cffi/tests.rs`, because a run
//! needs the front end and the VM, and `native` sits below both.

use crate::test_support::{CB_SO_COUNTER, build_callback_so};

#[test]
fn a_c_fn_that_writes_through_a_str_arg_does_not_poison_the_retained_buffer() {
    // `strtok` WRITES a NUL into its retained buffer to punch the token boundary. Chezzi `str` is
    // immutable, so a later call marshalling the SAME literal must see the ORIGINAL bytes, not
    // the mutated ones -- `retained_lookup` restores the buffer on a mismatch.
    let src = [
        "import std.ffi\nimport ptr from std.ffi",
        "extern \"libc\" {",
        "    fn strtok(s: str, d: str) -> ptr",
        "    fn strlen(s: str) -> int",
        "}",
        "p := strtok(\"uv,wx\", \",\")",
        "print(ffi.load_str(p))",
        "print(strlen(\"uv,wx\"))",
        "",
    ]
    .join("\n");
    let entry = write_deref_chz(&src);
    let (out, _e, res, _) = crate::vm::run_file(&entry);
    let _ = std::fs::remove_file(&entry);
    assert!(res.is_ok(), "faulted: {res:?}");
    assert_eq!(
        out, "uv\n5\n",
        "a str arg mutated by the C callee must be restored before the next call reuses it"
    );
}

#[test]
fn faulting_callback_is_invoked_only_once_per_extern_call() {
    // TICKET-060: libc `qsort` calls the comparator repeatedly regardless of the FIRST
    // invocation's result. A callback that faults on its first call must not be re-entered by
    // later invocations from the same `qsort` -- one fault is enough to abandon the extern call.
    // As currently implemented, `callback_trampoline` stashes only the LAST fault and keeps
    // re-entering the engine on every subsequent C-side callback invocation, so `count` is the
    // number of comparisons `qsort` performs (15 for this 10-element input), not 1.
    let src = [
        "import std.ffi\nimport ptr from std.ffi",
        "extern \"libc\" {",
        "    fn qsort(base: ptr, n: int, size: int, cmp: fn(ptr, ptr) -> int)",
        "}",
        "count := 0",
        "fn cmp(a: ptr, b: ptr) -> int {",
        "    count += 1",
        "    return 1 / 0",
        "}",
        "data := [5, 2, 9, 1, 7, 3, 8, 4, 6, 0]",
        "n := data.len()",
        "buf := ffi.alloc(n * 8)",
        "defer ffi.free(buf)",
        "for i in 0..n {",
        "    ffi.store_int64_at(buf, i * 8, data[i])",
        "}",
        "r := recover: qsort(buf, n, 8, cmp)",
        "print(count)",
        "print(r)",
        "",
    ]
    .join("\n");
    let entry = write_deref_chz(&src);
    let (out, _e, res, _) = crate::vm::run_file(&entry);
    let _ = std::fs::remove_file(&entry);
    assert!(res.is_ok(), "faulted: {res:?}");
    assert_eq!(
        out, "1\n!division by zero\n",
        "the comparator must fault exactly once, not be re-invoked by qsort's later comparisons"
    );
}

#[test]
fn str_arg_backing_cstring_must_outlive_a_ptr_returned_into_it() {
    // TICKET-060: `Cffi::call` frees the `CString` marshalled for a `str` param when the extern
    // call returns (`cstrings`, built at the `CType::Str` arm, dropped at the end of `call`). Any
    // C fn that returns a pointer INTO its `str` argument (`strchr` here) hands Chezzi a `ptr`
    // that dangles the instant `call` returns -- `ffi.load_str` on it then reads freed memory.
    // The corrupted content is heap-layout-dependent (varies run to run, confirmed non-`" world"`
    // over 10+ runs), so this asserts against the CORRECT value with a fixed custom message
    // rather than the (unstable) garbage `Cffi::call` currently produces.
    let src = "import std.ffi\nimport int32 from std.ffi\nextern \"libc\" {\n    fn strchr(s: str, c: int32) -> ffi.ptr\n}\np := strchr(\"hello world\", 32)\nprint(ffi.load_str(p))\n";
    let entry = write_deref_chz(src);
    let (out, _e, res, _) = crate::vm::run_file(&entry);
    let _ = std::fs::remove_file(&entry);
    assert!(res.is_ok(), "faulted: {res:?}");
    assert_eq!(
        out, " world\n",
        "a ptr returned into a str argument must not dangle once the extern call returns"
    );
}

#[test]
fn first_callback_fault_is_the_one_reraised() {
    // TICKET-060: `callback_trampoline` currently overwrites `*ctx.fault` on every invocation, so
    // C's later re-invocations (qsort keeps comparing after the comparator already faulted)
    // clobber the first fault with the last one. Each invocation here raises a DIFFERENT index
    // error (`count` grows every call), so the re-raised message pins down which invocation won.
    let src = [
        "import std.ffi\nimport ptr from std.ffi",
        "extern \"libc\" {",
        "    fn qsort(base: ptr, n: int, size: int, cmp: fn(ptr, ptr) -> int)",
        "}",
        "count := 0",
        "fn cmp(a: ptr, b: ptr) -> int {",
        "    count += 1",
        "    return [1][count + 4]",
        "}",
        "data := [5, 2, 9, 1, 7, 3, 8, 4, 6, 0]",
        "n := data.len()",
        "buf := ffi.alloc(n * 8)",
        "defer ffi.free(buf)",
        "for i in 0..n {",
        "    ffi.store_int64_at(buf, i * 8, data[i])",
        "}",
        "r := recover: qsort(buf, n, 8, cmp)",
        "print(r)",
        "",
    ]
    .join("\n");
    let entry = write_deref_chz(&src);
    let (out, _e, res, _) = crate::vm::run_file(&entry);
    let _ = std::fs::remove_file(&entry);
    assert!(res.is_ok(), "faulted: {res:?}");
    assert_eq!(
        out, "!index 5 out of bounds (len 1)\n",
        "the FIRST callback fault must be the one re-raised, not the last"
    );
}

#[test]
fn ptr_returned_into_a_str_arg_survives_a_later_extern_call() {
    // TICKET-060: a ptr returned into a str arg's C buffer must outlive not just the call that
    // returned it, but subsequent extern calls too (each of which allocates + frees its own
    // marshalled `str` args, potentially reusing the freed slot).
    let src = [
        "import std.ffi\nimport ptr from std.ffi",
        "import int32 from std.ffi",
        "extern \"libc\" {",
        "    fn strchr(s: str, c: int32) -> ptr",
        "    fn strlen(s: str) -> int",
        "}",
        "p := strchr(\"ticket 060 alpha beta\", 32)",
        "print(strlen(\"a fresh allocation to churn the heap after the call\") > 0)",
        "print(strlen(\"and a second one, longer than the first by some margin\") > 0)",
        "print(ffi.load_str(p))",
        "",
    ]
    .join("\n");
    let entry = write_deref_chz(&src);
    let (out, _e, res, _) = crate::vm::run_file(&entry);
    let _ = std::fs::remove_file(&entry);
    assert!(res.is_ok(), "faulted: {res:?}");
    assert_eq!(
        out, "true\ntrue\n 060 alpha beta\n",
        "a ptr returned into a str arg must survive later extern calls, not just the call that returned it"
    );
}

#[test]
fn interior_ptr_written_into_a_ptr_out_param_survives_the_call() {
    // TICKET-060: a `ptr` PARAM may be a C out-param the callee writes an interior pointer into
    // (strtol's endptr) -- that pointer must remain valid after the call returns too.
    let src = [
        "import std.ffi\nimport ptr from std.ffi",
        "import int32 from std.ffi",
        "extern \"libc\" {",
        "    fn strtol(s: str, endptr: ptr, base: int32) -> int",
        "}",
        "buf := ffi.alloc(8)",
        "defer ffi.free(buf)",
        "r := strtol(\"  -0x1fzz\", buf, 16)",
        "print(r)",
        "print(ffi.load_str(ffi.load_ptr(buf)))",
        "",
    ]
    .join("\n");
    let entry = write_deref_chz(&src);
    let (out, _e, res, _) = crate::vm::run_file(&entry);
    let _ = std::fs::remove_file(&entry);
    assert!(res.is_ok(), "faulted: {res:?}");
    assert_eq!(
        out, "-31\nzz\n",
        "an interior pointer written into a ptr out-param must survive the call"
    );
}

#[test]
fn callback_int_runs() {
    // End-to-end: a real `.chz` program passing a Chezzi closure as a callback to a C fn.
    // `apply(10, n => n*n) == 10*10 + 1`, against the known-correct output.
    let so = build_callback_so();
    let src = format!(
        "extern \"{}\" {{\n    fn apply(x: int, f: fn(int) -> int) -> int\n}}\n\nprint(apply(10, fn(n: int) -> int: n * n))\n",
        so.to_str().unwrap()
    );
    let out = crate::vm::run_capture(&src).expect("run");
    assert_eq!(out, "101\n");
}

#[test]
fn callback_void_return_runs() {
    // TICKET-061 W10-7: a callback param whose return is `nil` (void) — the commonest C
    // callback shape (foreach/twalk-style). `each(3, show)` prints "0", "1", "2".
    let so = build_callback_so();
    let src = format!(
        "extern \"{}\" {{\n    fn each(n: int, f: fn(int) -> None)\n}}\n\nfn show(i: int) {{\n    print(i)\n}}\n\neach(3, show)\n",
        so.to_str().unwrap()
    );
    let out = crate::vm::run_capture(&src).expect("run");
    assert_eq!(out, "0\n1\n2\n");
}

#[test]
fn callback_str_param_receives_copied_text() {
    // End-to-end: C passes a `const char*` to a Chezzi callback declared `fn(str) -> int`, copying
    // the bytes into an owned str for the call. `apply_s` returns f(s) + 1 -> 5 + 1 = 6. NULL and
    // non-UTF-8 C strings fault before the callback runs; C observes the zeroed result (0).
    let so = build_callback_so();
    let src = format!(
        "extern \"{}\" {{\n    fn apply_s(s: str, f: fn(str) -> int) -> int\n    fn apply_null_s(f: fn(str) -> int) -> int\n    fn apply_bad_utf8_s(f: fn(str) -> int) -> int\n    fn last_str_cb_ret() -> int\n}}\n\nfn show_cb(s: str) -> int {{\n    print(s)\n    return s.len()\n}}\n\nprint(apply_s(\"hello\", show_cb))\nr1 := recover: apply_null_s(show_cb)\nprint(r1)\nprint(last_str_cb_ret())\nr2 := recover: apply_bad_utf8_s(show_cb)\nprint(r2)\nprint(last_str_cb_ret())\n",
        so.to_str().unwrap()
    );
    let out = crate::vm::run_capture(&src).expect("run");
    assert_eq!(
        out,
        "hello\n6\n!callback argument 0 is NULL for a declared `str` parameter\n0\n!callback argument 0: C string is not valid UTF-8 (first bad byte at offset 0); read the raw bytes with ffi.load_uint8_at\n0\n"
    );
}

#[test]
fn callback_float_runs() {
    let so = build_callback_so();
    let src = format!(
        "extern \"{}\" {{\n    fn applyd(x: float, f: fn(float) -> float) -> float\n}}\n\nprint(applyd(2.5, fn(n: float) -> float: n + 1.0))\n",
        so.to_str().unwrap()
    );
    let out = crate::vm::run_capture(&src).expect("run");
    assert_eq!(out, "3.5\n");
}

#[test]
fn callback_repeated_calls_with_one_closure_keep_working() {
    // The same closure passed to the same extern fn repeatedly reuses its cached trampoline; each
    // call must disarm and re-arm cleanly and still run the Chezzi body.
    let so = build_callback_so();
    let src = format!(
        "extern \"{}\" {{\n    fn apply(x: int, f: fn(int) -> int) -> int\n}}\n\nk := 5\nc := fn(n: int) -> int: n + k\nprint(apply(10, c))\nprint(apply(20, c))\n",
        so.to_str().unwrap()
    );
    let out = crate::vm::run_capture(&src).expect("run");
    assert_eq!(out, "16\n26\n");
}

#[test]
fn callback_closures_with_distinct_captures_stay_wired_to_their_own_capture() {
    // Two closures share one body shape but capture different mutable locals; the cache keys on
    // closure identity, and interleaving the calls (plus writes to each capture) keeps each
    // closure wired to its own captured cell.
    let so = build_callback_so();
    let src = format!(
        "extern \"{}\" {{\n    fn apply(x: int, f: fn(int) -> int) -> int\n}}\n\nfn make(start: int) -> fn(int) -> int {{\n    n := start\n    return fn(x: int) -> int {{\n        n += 1\n        return x + n\n    }}\n}}\n\na := make(10)\nb := make(100)\nprint(apply(0, a))\nprint(apply(0, b))\nprint(apply(0, a))\nprint(apply(0, b))\n",
        so.to_str().unwrap()
    );
    let out = crate::vm::run_capture(&src).expect("run");
    assert_eq!(out, "12\n102\n13\n103\n");
}

/// Write a `.chz` program to a unique temp file (so `import std.ffi` resolves via the graph
/// resolver — the standalone `run_capture` path can't resolve module-member calls).
fn write_deref_chz(src: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!(
        "chezzi_ffideref_{}_{}.chz",
        std::process::id(),
        CB_SO_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::write(&path, src).expect("write temp .chz");
    path
}

#[test]
fn ffi_deref_load_runs() {
    // End-to-end: a C fn returns a `ptr` to a struct { int32 a@0; int64 b@8; double c@16 }; the
    // Chezzi side reads each field via the ffi load builtins and prints them. This is the
    // end-to-end golden for the deref builtins (callbacks set the precedent: no examples/ file,
    // only the in-crate golden test — an examples/ golden would need `cc` at golden-test time).
    let so = build_callback_so();
    let src = format!(
        "import std.ffi\nimport ptr from std.ffi\n\
extern \"{}\" {{\n    fn mkrec() -> ffi.ptr\n}}\n\n\
p := mkrec()\n\
print(ffi.load_int32_at(p, 0))\n\
print(ffi.load_int64_at(p, 8))\n\
print(ffi.load_float_at(p, 16))\n",
        so.to_str().unwrap()
    );
    let entry = write_deref_chz(&src);
    let (out, _e, res, _) = crate::vm::run_file(&entry);
    let _ = std::fs::remove_file(&entry);
    assert!(res.is_ok(), "faulted: {res:?}");
    assert_eq!(out, "-3\n70000\n2.5\n");
}

#[test]
fn ffi_deref_store_then_load_runs() {
    // Round-trip through C-owned memory: store into the static record's fields, then read back.
    // (mkrec returns the SAME static each call, so a store is observable on the next load.)
    let so = build_callback_so();
    let src = format!(
        "import std.ffi\nimport ptr from std.ffi\n\
extern \"{}\" {{\n    fn mkrec() -> ffi.ptr\n}}\n\n\
p := mkrec()\n\
ffi.store_int32_at(p, 0, 99)\n\
ffi.store_float_at(p, 16, 1.5)\n\
print(ffi.load_int32_at(p, 0))\n\
print(ffi.load_float_at(p, 16))\n",
        so.to_str().unwrap()
    );
    let entry = write_deref_chz(&src);
    let (out, _e, res, _) = crate::vm::run_file(&entry);
    let _ = std::fs::remove_file(&entry);
    assert!(res.is_ok(), "faulted: {res:?}");
    assert_eq!(out, "99\n1.5\n");
}

#[test]
fn ffi_deref_runs() {
    // The M:N engine reaches the deref builtins through the engine-neutral host path.
    // (mkrec's static is process-global; this test only reads.) (Formerly cross-checked
    // `run_file` against `run_file_with(entry, HostConfig::default())` — but `run_file` IS
    // verbatim `run_file_with(entry, HostConfig::default())` (`vm::run_file`'s doc), so that
    // was a tautology comparing a value to itself under two spellings; M:N is the only engine
    // now, so one run compared against the known-correct output is the whole test.)
    let so = build_callback_so();
    let src = format!(
        "import std.ffi\nimport ptr from std.ffi\n\
extern \"{}\" {{\n    fn mkrec() -> ffi.ptr\n}}\n\n\
p := mkrec()\n\
print(ffi.load_int32_at(p, 0))\n",
        so.to_str().unwrap()
    );
    let entry = write_deref_chz(&src);
    let (out, _e, res, _) = crate::vm::run_file(&entry);
    let _ = std::fs::remove_file(&entry);
    assert!(res.is_ok(), "faulted: {res:?}");
    assert_eq!(out, "-3\n");
}

/// C-buffer alloc layer end-to-end: `ffi.alloc` a buffer of N int64 slots, fill it from a Chezzi
/// list via `store_int64_at`, read them back via `load_int64_at`, `ffi.free`. No `.so` needed
/// (the buffer is process-local libc memory). Linux-gated like the other ffi goldens.
#[test]
#[cfg(target_os = "linux")]
fn ffi_alloc_fill_read_runs() {
    let src = concat!(
        "import std.ffi\nimport ptr from std.ffi\n",
        "data := [10, 20, 30, 40]\n",
        "p := ffi.alloc(data.len() * 8)\n",
        "for i in 0..data.len() {\n",
        "    ffi.store_int64_at(p, i * 8, data[i])\n",
        "}\n",
        "for i in 0..data.len() {\n",
        "    print(ffi.load_int64_at(p, i * 8))\n",
        "}\n",
        "ffi.free(p)\n",
    );
    let entry = write_deref_chz(src);
    let (out, _e, res, _) = crate::vm::run_file(&entry);
    let _ = std::fs::remove_file(&entry);
    assert!(res.is_ok(), "faulted: {res:?}");
    assert_eq!(out, "10\n20\n30\n40\n");
}

/// `alloc_zeroed` returns zeroed memory; reading before any store yields 0.
#[test]
#[cfg(target_os = "linux")]
fn ffi_alloc_zeroed_runs() {
    let src = concat!(
        "import std.ffi\nimport ptr from std.ffi\n",
        "p := ffi.alloc_zeroed(32)\n",
        "for i in 0..4 {\n",
        "    print(ffi.load_int64_at(p, i * 8))\n",
        "}\n",
        "ffi.free(p)\n",
    );
    let entry = write_deref_chz(src);
    let (out, _e, res, _) = crate::vm::run_file(&entry);
    let _ = std::fs::remove_file(&entry);
    assert!(res.is_ok(), "faulted: {res:?}");
    assert_eq!(out, "0\n0\n0\n0\n");
}

/// A pinned callback survives as a stored C pointer and fires during a LATER extern call on the
/// same thread: `signal(10, h)` stores the pinned trampoline and returns; `raise(10)` re-enters C,
/// which invokes it while the `raise` extern call has the active extern door open. The handler
/// mutates its captured counter and prints the signal number.
#[test]
#[cfg(target_os = "linux")]
fn pinned_callback_runs_during_a_later_extern_call() {
    let src = r#"import std.ffi

extern "libc" {
    fn signal(sig: int, h: fn(int) -> int) -> ffi.ptr
    fn raise(sig: int) -> int
}

fn main() {
    count := 0
    label := "pinned-handler"
    handler := fn(sig: int) -> int {
        count += 1
        print("{label} {sig} {count}")
        return 0
    }
    h := ffi.pin(handler)
    signal(10, h)
    r := raise(10)
    print("raise={r} count={count}")
    ffi.unpin(h)
}
main()
"#;
    let entry = write_deref_chz(src);
    let (out, _e, res, _) = crate::vm::run_file(&entry);
    let _ = std::fs::remove_file(&entry);
    assert!(res.is_ok(), "faulted: {res:?}");
    assert_eq!(
        out, "pinned-handler 10 1\nraise=0 count=1\n",
        "a pinned handler stored by signal() must run during the later raise() extern call"
    );
}

/// The pin table roots the closure and its captures across an extern call: under GC stress (collect
/// at every safepoint) a handler that reads a captured `str` after allocating lists still sees it.
#[test]
#[cfg(target_os = "linux")]
fn pinned_callback_captured_str_survives_gc_stress() {
    let src = r#"import std.ffi

extern "libc" {
    fn signal(sig: int, h: fn(int) -> int) -> ffi.ptr
    fn raise(sig: int) -> int
}

fn main() {
    label := "pinned-gc"
    counter := 0
    handler := fn(sig: int) -> int {
        counter += 1
        acc := 0
        for i in 0..64 {
            xs := [i, i + 1, i + 2]
            acc += xs.len()
        }
        print("{label} {sig} {counter} {acc}")
        return 0
    }
    h := ffi.pin(handler)
    signal(10, h)
    r := raise(10)
    print("{r} {counter}")
    ffi.unpin(h)
}
main()
"#;
    let entry = write_deref_chz(src);
    let (out, _e, res, _) = crate::vm::run_file_stress(&entry);
    let _ = std::fs::remove_file(&entry);
    assert!(res.is_ok(), "faulted under GC stress: {res:?}");
    assert_eq!(
        out, "pinned-gc 10 1 192\n0 1\n",
        "the pinned closure and its captured str must stay rooted while C holds the pointer"
    );
}

/// Double-pin and unpin-of-unpinned are recoverable errors, not silent success or a crash.
#[test]
#[cfg(target_os = "linux")]
fn ffi_pin_double_and_unknown_unpin_are_recoverable() {
    let src = r#"import std.ffi

fn main() {
    h := ffi.pin(fn(x: int) -> int: x)
    r1 := recover: ffi.pin(h)
    print(r1)
    ffi.unpin(h)
    r2 := recover: ffi.unpin(h)
    print(r2)
}
main()
"#;
    let entry = write_deref_chz(src);
    let (out, _e, res, _) = crate::vm::run_file(&entry);
    let _ = std::fs::remove_file(&entry);
    assert!(res.is_ok(), "faulted: {res:?}");
    assert_eq!(
        out,
        "!ffi.pin: this callback is already pinned; unpin it before pinning it again\n\
!ffi.unpin: this callback is not pinned\n",
        "double pin / unknown unpin must be recoverable errors"
    );
}
