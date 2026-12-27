//! Real-PROCESS tests for gaps.md **W6-8**: a STORED FFI callback (one C keeps past the extern call
//! that received it — `signal`, `atexit`, GLib, …) used to dangle into a SIGSEGV from checker-clean
//! code, because the libffi trampoline was `ffi_closure_free`d when the extern call returned while C
//! still held its code pointer.
//!
//! Stored/cross-thread callbacks stay DEFERRED — but the deferral is now a LOUD, defined abort
//! instead of undefined behavior: an ARMED trampoline is leaked and POISONED (its atomic armed flag
//! cleared), so a later invocation from C — or one on any thread other than the caller — writes a
//! named message straight to fd 2 and `abort()`s. That path calls nothing else: it may run from a C
//! signal handler, where only async-signal-safe calls are legal, and where the earlier queued-stdout
//! drain deadlocked against the stream writer thread (see `callback_poison_abort`). The program's own
//! buffered stdout is therefore discarded on this path, exactly as it is on any other crash.
//!
//! The leak that buys that guarantee has to stay inside its stated ceiling, which is what the other
//! tests here pin:
//! - it is per callback-passing extern CALL, never per *attempt* — a trampoline that was never armed
//!   (the extern call bailed during arg marshalling, so C never saw the code pointer) is still freed;
//! - exhausting libffi's exec-closure pool is a clean, recoverable Chezzi error, never a crash.
//!
//! Must be subprocess tests: the first program dies on SIGABRT, so it can never be an `examples/*.chz`
//! stdout golden, and FFI UB is memory-layout dependent (that is exactly how the `Box<Cif>` bug
//! slipped past the goldens — see `boxed_callback_cif_address_is_stable_across_moves`).
#![cfg(target_os = "linux")]

use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::PathBuf;
use std::process::Command;

#[path = "support/tmp_dir.rs"]
mod tmp_dir;

use tmp_dir::TmpDir;

/// `chezzi run <entry>` with **core dumps disabled** in the child. One of these tests aborts the
/// child on purpose; without this the suite deposits a core dump per run on any host with
/// `kernel.core_pattern=|…systemd-coredump` (i.e. a stock distro).
fn chezzi(entry: &PathBuf) -> std::process::Output {
    chezzi_cmd(entry).output().expect("spawn chezzi")
}

/// The `Command` behind [`chezzi`], for the one test that needs to control WHEN the child's stdout
/// pipe is drained.
fn chezzi_cmd(entry: &PathBuf) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_chezzi"));
    cmd.arg("run");
    cmd.arg(entry);
    // `RLIMIT_CORE = 1`, not 0: a stock distro pipes `kernel.core_pattern` into `systemd-coredump`,
    // and for a PIPED pattern the kernel ignores the size limit — except for the special value 1,
    // which is the documented "abort this dump" switch (core(5)). For a plain-file pattern 1 is
    // below `min_coredump` and skips the dump too.
    // SAFETY: `setrlimit` is async-signal-safe and touches only the child's own rlimits, which is
    // exactly what `pre_exec` allows between fork and exec.
    unsafe {
        cmd.pre_exec(|| {
            let one = libc::rlimit {
                rlim_cur: 1,
                rlim_max: 1,
            };
            libc::setrlimit(libc::RLIMIT_CORE, &one);
            Ok(())
        });
    }
    cmd
}

/// Reads one `/proc/self/status` field (in kB) from inside the program under test — the only way to
/// see a child's own memory growth without a `wait4` rusage hook.
const PROC_FIELD: &str = r#"import std.io
import std.string

fn field(key: str) -> int {
    match io.read_file("/proc/self/status") {
        ?s {
            for line in s.split("\n") {
                if line.starts_with(key) {
                    v := line.replace(key, "").replace("kB", "").strip()
                    match v.to_int() {
                        ?n { return n }
                        !_ { return -3 }
                    }
                }
            }
            return -2
        }
        !e {
            return -1
        }
    }
}
"#;

/// The gaps.md W6-8 repro verbatim: `signal(10, handler)` STORES the trampoline, then `raise(10)`
/// makes C invoke it after the `signal` extern call has already returned.
const REPRO: &str = r#"import ptr from std.ffi

extern "libc.so.6" {
    fn signal(sig: int, h: fn(int) -> int) -> ptr
    fn raise(sig: int) -> int
}

fn handler(sig: int) -> int {
    print("handler", sig)
    return 0
}

h := signal(10, handler)
print(raise(10))
"#;

#[test]
fn stored_callback_aborts_loudly() {
    {
        let t = TmpDir::new();
        let entry = t.write("main.chz", REPRO);
        let out = chezzi(&entry);
        let stderr = String::from_utf8_lossy(&out.stderr);

        // SIGABRT (6), never SIGSEGV (11) and never a silent success: the poison stub must abort,
        // not unwind (unwinding out of Rust into a C frame is itself UB).
        assert_eq!(
            out.status.signal(),
            Some(libc::SIGABRT),
            "a stored FFI callback must abort loudly, got status {:?} signal {:?}; \
             stderr: {stderr}",
            out.status.code(),
            out.status.signal(),
        );
        assert!(
            stderr.contains("stored/cross-thread callbacks are not supported"),
            "the abort must name the unsupported feature; stderr: {stderr}"
        );
        // An intentional abort must not litter the host with core dumps (see `chezzi()`).
        assert!(
            !out.status.core_dumped(),
            "the deliberately-aborting child must not dump core"
        );
    }
}

/// The poison path must reach `abort()` even when the stream writer thread is WEDGED — it may call
/// nothing but `write(2)` and `abort()`. An earlier cut drained the streamed sink first
/// (`vm::stream::flush_stream`) so the program's queued stdout would survive the abort; that is an
/// unbounded blocking rendezvous (`Msg::Flush(ack)` + `rx.recv()` with no timeout) whose only
/// servicer is the writer thread, so with the writer parked in `write_all` on a full pipe the poison
/// stub waited forever: no SIGABRT, no exit, no core — strictly worse than the SIGSEGV it replaced.
/// This test pins the no-hang property by holding the child's stdout pipe FULL and UNREAD across the
/// abort and never draining it until the child has already exited. Re-adding any queue drain to
/// `callback_poison_abort` fails here as a timeout. The program's buffered stdout is discarded on
/// this path by design; the diagnostic goes straight to fd 2 and is never queued.
#[test]
fn abort_diagnoses_even_with_a_full_unread_stdout_pipe() {
    // 20k numbered lines is ~108 kB — well past a 64 kB pipe buffer — and this test deliberately
    // does NOT read the child's stdout until the child is long past its last `print`. The writer
    // thread therefore blocks on a full pipe with the tail of the program still sitting in the
    // queue: exactly the state that wedged the drain.
    const SRC: &str = r#"import ptr from std.ffi

extern "libc.so.6" {
    fn signal(sig: int, h: fn(int) -> int) -> ptr
    fn raise(sig: int) -> int
}

fn handler(sig: int) -> int {
    return 0
}

for i in 0..20000 {
    print(i)
}
print("about to raise")
h := signal(10, handler)
r := raise(10)
"#;
    {
        let t = TmpDir::new();
        let entry = t.write("main.chz", SRC);
        let mut child = chezzi_cmd(&entry)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("spawn chezzi");
        // Poll for exit WITHOUT reading stdout, so the writer thread stays parked on the full pipe
        // for the whole window. A poison path that waits on that writer never exits and trips the
        // deadline; `write(2)` + `abort()` exits promptly regardless of the pipe's state.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let status = loop {
            match child.try_wait().expect("try_wait chezzi") {
                Some(s) => break s,
                None if std::time::Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!(
                        "the poison abort HUNG with the stdout pipe full and unread — \
                         `callback_poison_abort` must call nothing but write(2) and abort()"
                    );
                }
                None => std::thread::sleep(std::time::Duration::from_millis(25)),
            }
        };
        // Only now drain the pipes (the child is already gone, so this cannot rescue a hang).
        let out = child.wait_with_output().expect("wait chezzi");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            status.signal(),
            Some(libc::SIGABRT),
            "expected the poison abort; stderr: {stderr}"
        );
        assert!(
            stderr.contains("stored/cross-thread callbacks are not supported"),
            "the abort must name the unsupported feature; stderr: {stderr}"
        );
    }
}

/// A callback C stored and invokes from ITS OWN thread must abort just as loudly — never re-enter the
/// VM off-thread. Two guards cover it: the `armed` flag is atomic (so the trampoline's load and the
/// poison store are not a data race), and the owner-thread check aborts unconditionally even if a
/// foreign thread observes a stale `armed`. Which of the two fires here is a scheduling race; both
/// print the same `stored/cross-thread callbacks are not supported` tail, and neither may run the
/// Chezzi body.
///
/// This is a REGRESSION PIN, not a red-first repro: `pthread_create` returns microseconds before the
/// child thread gets going, so the poison store almost always wins and the `armed` guard is what
/// fires. The owner-thread guard was shown necessary by widening the armed window (a 300 ms sleep
/// before `drop(callback_closures)`): with it, the pre-fix build ran the Chezzi callback body on the
/// C-spawned thread and exited 0, while the fixed build aborts on the cross-thread message.
#[test]
fn cross_thread_stored_callback_aborts_without_entering_the_vm() {
    const SRC: &str = r#"import std.ffi

extern "libc.so.6" {
    fn pthread_create(t: ffi.ptr, attr: ffi.ptr, f: fn(ffi.ptr) -> ffi.ptr, arg: ffi.ptr) -> int
    fn usleep(us: int) -> int
}

fn worker(a: ffi.ptr) -> ffi.ptr {
    print("VM RE-ENTERED OFF-THREAD")
    return ffi.null()
}

tid := ffi.alloc(8)
rc := pthread_create(tid, ffi.null(), worker, ffi.null())
print("created {rc}")
u := usleep(2000000)
print("NO ABORT")
"#;
    {
        let t = TmpDir::new();
        let entry = t.write("main.chz", SRC);
        let out = chezzi(&entry);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            out.status.signal(),
            Some(libc::SIGABRT),
            "a callback invoked from a C-spawned thread must abort, got status {:?} \
             signal {:?}; stdout: {stdout} stderr: {stderr}",
            out.status.code(),
            out.status.signal(),
        );
        assert!(
            stderr.contains("stored/cross-thread callbacks are not supported"),
            "the abort must name the unsupported feature; stderr: {stderr}"
        );
        assert!(
            !stdout.contains("VM RE-ENTERED OFF-THREAD") && !stdout.contains("NO ABORT"),
            "the foreign thread must never run the Chezzi callback body; stdout: {stdout}"
        );
    }
}

/// The poison-and-leak is for trampolines C might have STORED. A call that faults while marshalling a
/// LATER argument never reaches `ffi_call`, so C provably never saw the code pointer — freeing it is
/// the only correct choice, and leaking it would grow the exec-closure pool on a pure `recover` retry
/// loop that never enters C at all.
#[test]
fn unarmed_callback_trampoline_is_freed_not_leaked() {
    // `puts` resolves, but the second arg has an interior NUL — `CString::new` rejects it, so the
    // extern call bails AFTER the callback trampoline for arg 0 was allocated and BEFORE `ffi_call`.
    // Peak RSS is compared against the SAME program at `WARM` iterations, so the check is a growth
    // measurement, not a hard-coded footprint.
    let src = |iters: usize| {
        format!(
            r#"{PROC_FIELD}
extern "libc.so.6" {{
    fn puts(h: fn(int) -> int, s: str) -> int
}}

fn cb(x: int) -> int {{
    return x
}}

bad := "a" + chr(0) + "b"
errs := 0
for i in 0..{iters} {{
    r := recover: puts(cb, bad)
    match r {{
        ?v {{}}
        !e {{ errs = errs + 1 }}
    }}
}}
hw := field("VmHWM:")
print("errs={{errs}} hwm={{hw}}")
"#
        )
    };
    const ITERS: usize = 50_000;
    /// Enough attempts for the JIT to compile the loop: its memory is a fixed cost, not a leak.
    const WARM: usize = 10_000;
    {
        let peak = |iters: usize| {
            let t = TmpDir::new();
            let entry = t.write("main.chz", &src(iters));
            let out = chezzi(&entry);
            let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
            assert!(
                stdout.starts_with(&format!("errs={iters} hwm=")),
                "every attempt must fault recoverably; stdout: {stdout} stderr: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            stdout
                .trim()
                .rsplit_once('=')
                .unwrap()
                .1
                .parse::<i64>()
                .unwrap()
        };
        // The probe must have WORKED. `field()` answers with the sentinels -1 (unreadable
        // /proc/self/status), -2 (no such field) or -3 (unparsable value) rather than faulting, and
        // both runs would then return the SAME sentinel — `looped - base == 0` passes the growth
        // assertion below while measuring nothing at all. A green suite is not coverage.
        let assert_probed = |kb: i64, iters: usize| {
            assert!(
                kb > 0,
                "the VmHWM probe failed (sentinel {kb}) at {iters} iterations — the leak \
                 assertion below would be vacuous"
            );
            kb
        };
        // Leaking all 50k unarmed trampolines cost ~21 MB of peak RSS (200k cost 72 MB); freeing
        // them keeps the peak flat, well inside 8 MB of run-to-run slack.
        let (base, looped) = (
            assert_probed(peak(WARM), WARM),
            assert_probed(peak(ITERS), ITERS),
        );
        assert!(
            looped - base < 8_000,
            "an unarmed callback trampoline must be freed, not leaked: peak RSS grew \
             {base} kB -> {looped} kB from {WARM} to {ITERS} never-armed attempts"
        );
    }
}

/// A C call that caps the address space waits for a VM thread still being born, here the stdout writer
/// that `print` starts. Without the wait the thread finds no memory for its signal stack and aborts
/// the process (3 of 3 runs). `getpid` comes first: the wait is not only for a thread's first call.
#[test]
fn a_c_call_that_caps_memory_waits_for_a_thread_being_born() {
    let t = TmpDir::new();
    let entry = t.write(
        "main.chz",
        &format!(
            r#"import std.ffi

extern "libc.so.6" {{
    fn getpid() -> int
    fn setrlimit(res: int, lim: ffi.ptr) -> int
}}

rl := ffi.alloc(16)
ffi.store_int64_at(rl, 0, 1048576)
ffi.store_int64_at(rl, 8, 1048576)
_ := getpid()
print("warm")
rc := setrlimit({rlimit_as}, rl)
"#,
            rlimit_as = libc::RLIMIT_AS,
        ),
    );
    let out = chezzi(&entry);
    assert!(
        out.status.success(),
        "{:?}; stderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "warm\n");
}

/// A program that creates many DISTINCT callback closures (each with its own identity, so each
/// caches a trampoline) makes libffi's exec-closure pool exhaustible. That must surface as a clean,
/// recoverable Chezzi error — `libffi::low::closure_alloc()` would instead `assume_init()` an
/// uninitialised code pointer and hand `ffi_prep_closure_loc` a NULL handle to write through
/// (SIGSEGV). Repeated calls with the SAME closure reuse one trampoline and no longer grow the
/// pool; this loop passes a fresh closure value each iteration to force distinct identities.
#[test]
fn exhausted_closure_pool_faults_cleanly_instead_of_crashing() {
    // The program caps its OWN address space (via libc `setrlimit`) once the interpreter is up —
    // `ulimit -v` from outside can't, because startup transiently reserves ~1.2 GB for the front-end
    // stack thread. The cap is below what the process already uses, so every later mapping fails and
    // the pool ends at the page the first `qsort` mapped (28 closures). A cap of `VmSize` plus some
    // headroom was not stable: a new thread's malloc arena moves `VmSize` by 64 MB.
    let src = format!(
        r#"import std.ffi

extern "libc.so.6" {{
    fn qsort(base: ffi.ptr, n: int, size: int, cmp: fn(ffi.ptr, ffi.ptr) -> int)
    fn setrlimit(res: int, lim: ffi.ptr) -> int
}}

fn cmp(a: ffi.ptr, b: ffi.ptr) -> int {{
    x := ffi.load_int64(a)
    y := ffi.load_int64(b)
    if x < y {{
        return -1
    }}
    if x > y {{
        return 1
    }}
    return 0
}}

buf := ffi.alloc(16)
ffi.store_int64_at(buf, 0, 9)
ffi.store_int64_at(buf, 8, 4)
# Map the pool's first page, and start the output thread, BEFORE capping.
qsort(buf, 2, 8, cmp)
print("warm")
rl := ffi.alloc(16)
ffi.store_int64_at(rl, 0, 1048576)
ffi.store_int64_at(rl, 8, 1048576)
rc := setrlimit({rlimit_as}, rl)
ffi.free(rl)
if rc != 0 {{
    print("setrlimit failed")
}}

for i in 0..2000000 {{
    c := fn(a: ffi.ptr, b: ffi.ptr) -> int {{
        return cmp(a, b) + (i - i)
    }}
    r := recover: qsort(buf, 2, 8, c)
    match r {{
        ?v {{}}
        !e {{
            print("clean: {{e.error()}}")
            break
        }}
    }}
}}
print("survived")
"#,
        rlimit_as = libc::RLIMIT_AS,
    );
    {
        let t = TmpDir::new();
        let entry = t.write("main.chz", &src);
        let out = chezzi(&entry);
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert_eq!(
            out.status.signal(),
            None,
            "running the closure pool dry must not kill the process; stdout: {stdout} \
             stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            stdout.contains("FFI closure pool is exhausted") && stdout.ends_with("survived\n"),
            "exhaustion must be a recoverable fault; stdout: {stdout} stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

/// A repeated callback-passing extern call with the SAME Chezzi callback (identity + signature +
/// thread) must reuse one cached trampoline instead of leaking a fresh libffi closure + CIF +
/// userdata on every call. Before the cache, a 50,000-call `qsort` loop grew peak RSS by ~20 MB and
/// added hundreds of `/proc/self/maps` VMAs (one W^X page pair per ~130 leaked closures). Measured
/// across two processes (10,000 vs 50,000 iterations) after the runtime's warm-up print, so the growth
/// check measures the callback path itself.
#[test]
fn repeated_callback_calls_reuse_one_trampoline() {
    let src = |iters: usize| {
        format!(
            r#"{PROC_FIELD}
import std.ffi
import ptr from std.ffi

extern "libc.so.6" {{
    fn qsort(base: ffi.ptr, n: int, size: int, cmp: fn(ffi.ptr, ffi.ptr) -> int)
}}

fn cmp(a: ffi.ptr, b: ffi.ptr) -> int {{
    x := ffi.load_int64_at(a, 0)
    y := ffi.load_int64_at(b, 0)
    if x < y {{
        return -1
    }}
    if x > y {{
        return 1
    }}
    return 0
}}

fn maps_lines() -> int {{
    match io.read_file("/proc/self/maps") {{
        ?s {{
            n := 0
            for line in s.split("\n") {{
                if line.len() > 0 {{
                    n += 1
                }}
            }}
            return n
        }}
        !_ {{
            return -1
        }}
    }}
}}

print("warm")
buf := ffi.alloc(16)
ffi.store_int64_at(buf, 0, 9)
ffi.store_int64_at(buf, 8, 4)
for i in 0..{iters} {{
    qsort(buf, 2, 8, cmp)
}}
ffi.free(buf)
hw := field("VmHWM:")
mc := maps_lines()
print("hwm={{hw}}")
print("maps={{mc}}")
"#
        )
    };
    const ITERS: usize = 50_000;
    /// Enough calls for the JIT to compile the loop: its memory is a fixed cost, not a leak.
    const WARM: usize = 10_000;
    let measure = |iters: usize| -> (i64, i64) {
        let t = TmpDir::new();
        let entry = t.write("main.chz", &src(iters));
        let out = chezzi(&entry);
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success(),
            "the qsort loop must run successfully; stdout: {stdout} stderr: {stderr}"
        );
        let parse = |key: &str| -> i64 {
            stdout
                .lines()
                .find_map(|l| l.strip_prefix(key))
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or_else(|| {
                    panic!("missing/invalid {key} in stdout: {stdout} stderr: {stderr}")
                })
        };
        (parse("hwm="), parse("maps="))
    };
    let (base_hwm, base_maps) = measure(WARM);
    let (loop_hwm, loop_maps) = measure(ITERS);
    assert!(
        base_hwm > 0 && base_maps > 0,
        "the /proc/self probes must have worked (hwm={base_hwm}, maps={base_maps})"
    );
    assert!(
        loop_hwm - base_hwm < 8_000,
        "repeated calls with the same callback must reuse one trampoline, not leak per call: \
         peak RSS grew {base_hwm} kB -> {loop_hwm} kB from {WARM} to {ITERS} calls"
    );
    assert!(
        loop_maps - base_maps < 50,
        "repeated calls with the same callback must reuse one trampoline, not leak per call: \
         /proc/self/maps grew {base_maps} -> {loop_maps} lines from {WARM} to {ITERS} calls"
    );
}

/// `ffi.unpin(h)` poisons the pinned trampoline's code pointer (C may still hold it). C then stores
/// the pointer via `signal` and invokes it later during `raise`: the stale pointer must abort
/// loudly with the pinned-poison message, never run the Chezzi body and never use-after-free.
#[test]
fn pinned_callback_after_unpin_aborts_loudly() {
    const SRC: &str = r#"import std.ffi

extern "libc.so.6" {
    fn signal(sig: int, h: fn(int) -> int) -> ffi.ptr
    fn raise(sig: int) -> int
}

fn handler(sig: int) -> int {
    print("PINNED BODY RAN", sig)
    return 0
}

h := ffi.pin(handler)
_ := signal(10, h)
ffi.unpin(h)
_ := raise(10)
print("NO ABORT")
"#;
    let t = TmpDir::new();
    let entry = t.write("main.chz", SRC);
    let out = chezzi(&entry);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.signal(),
        Some(libc::SIGABRT),
        "a pinned callback invoked after ffi.unpin must abort, got status {:?} signal {:?}; \
         stdout: {stdout} stderr: {stderr}",
        out.status.code(),
        out.status.signal(),
    );
    assert!(
        stderr.contains("pinned callback invoked after ffi.unpin"),
        "the abort must name the unpinned pin; stderr: {stderr}"
    );
    assert!(
        !stdout.contains("PINNED BODY RAN") && !stdout.contains("NO ABORT"),
        "the poisoned pinned trampoline must never run the Chezzi body; stdout: {stdout}"
    );
    assert!(
        !out.status.core_dumped(),
        "the deliberately-aborting child must not dump core"
    );
}

/// A pinned callback invoked on an OS thread other than the one with an active extern call has no
/// extern door there: it aborts loudly with the no-door message (distinct from the unpin message),
/// never re-enters the VM off-thread.
#[test]
fn pinned_callback_from_foreign_thread_aborts_loudly() {
    const SRC: &str = r#"import std.ffi

extern "libc.so.6" {
    fn pthread_create(t: ffi.ptr, attr: ffi.ptr, f: fn(ffi.ptr) -> ffi.ptr, arg: ffi.ptr) -> int
    fn usleep(us: int) -> int
}

fn worker(a: ffi.ptr) -> ffi.ptr {
    print("VM RE-ENTERED OFF-THREAD")
    return ffi.null()
}

h := ffi.pin(worker)
tid := ffi.alloc(8)
rc := pthread_create(tid, ffi.null(), h, ffi.null())
print("created {rc}")
_ := usleep(2000000)
print("NO ABORT")
"#;
    let t = TmpDir::new();
    let entry = t.write("main.chz", SRC);
    let out = chezzi(&entry);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.signal(),
        Some(libc::SIGABRT),
        "a pinned callback invoked from a foreign thread must abort, got status {:?} signal \
         {:?}; stdout: {stdout} stderr: {stderr}",
        out.status.code(),
        out.status.signal(),
    );
    assert!(
        stderr.contains("pinned callback invoked with no active extern call on this thread"),
        "the foreign-thread abort must name the missing same-thread extern door; stderr: {stderr}"
    );
    assert!(
        !stderr.contains("pinned callback invoked after ffi.unpin"),
        "a foreign-thread pinned abort is not the after-unpin poison; stderr: {stderr}"
    );
    assert!(
        !stdout.contains("VM RE-ENTERED OFF-THREAD") && !stdout.contains("NO ABORT"),
        "the foreign thread must never run the Chezzi callback body; stdout: {stdout}"
    );
    assert!(
        !out.status.core_dumped(),
        "the deliberately-aborting child must not dump core"
    );
}
