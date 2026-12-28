//! C callbacks into Chezzi: the cached per-call trampolines, the pinned (stored) ones, and the
//! per-thread frame of the active extern call that both read.

use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::*;

/// A process-unique identity for one callback closure value, allocated by [`next_callback_id`].
/// The VM interns its callback args in the run-shared `CallbackRoots` table and hands out one of
/// these tokens; the trampoline cache keys on it together with the C signature and owner thread.
pub type CallbackId = u64;

/// Allocate a process-unique [`CallbackId`]. The counter is process-wide (not per-run) so two runs
/// in one test process never collide in the process-global trampoline cache.
pub fn next_callback_id() -> CallbackId {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// The userdata a cached callback trampoline closes over. The SIGNATURE half (`params`, `ret`,
/// `owner`) is fixed when the cache entry is built and never changes; the ACTIVATION half
/// (`armed`, `host`, `arg_index`, `fault`) is written by `Cffi::call` only while `armed == false`,
/// then published by the `Release` store to `armed`, and read by [`callback_trampoline`] after its
/// `Acquire` load. `owner` is the thread the entry belongs to: the cache key includes it, so only
/// that thread ever activates this entry.
struct TrampolineCtx {
    /// The ARMED flag, and the ONLY field ever written after C can see the code pointer. `Cffi::call`
    /// sets it (`Release`) as its last act before `ffi_call`; the activation guard clears it
    /// (`Release`) when the call returns, so an idle stored pointer aborts loudly.
    ///
    /// ATOMIC, not a plain `bool`: a C library that STORED the pointer can invoke the trampoline from
    /// ANOTHER thread (`signal`+`alarm` delivers to an arbitrary thread; GLib/libuv/ALSA call back on
    /// their own), so that load races this store.
    armed: AtomicBool,
    /// The thread that owns this cache entry and will make its `ffi_call`. Written once at
    /// construction, BEFORE the code pointer exists in C, and never mutated: no race to read it.
    ///
    /// An atomic `armed` still cannot stop a foreign thread from observing a STALE `true` in the
    /// window around the disarm store, so this is the race-free half of the guard: the callback
    /// contract is same-thread-during-the-call, so an invocation on any other thread aborts
    /// unconditionally rather than dereferencing `host`.
    owner: libc::pthread_t,
    // Filled in per activation after the whole arg-reading loop finishes (see `Cffi::call`); a
    // final use of the `&mut dyn Host` so later `host.arg_*` reborrows cannot invalidate it.
    // Published by the `armed` Release store, read after the Acquire load; cleared only while
    // disarmed. The `'static` trait-object lifetime is erased here because the pointer is only
    // dereferenced synchronously while the original borrow is live (same `armed` + owner guard).
    host: Option<*mut (dyn Host + 'static)>,
    arg_index: usize,
    /// Owned copies of the callback signature (stable heap addresses for the whole cache lifetime:
    /// the cached trampoline outlives the `Cffi` call and may be reused by another `Cffi` with the
    /// same signature).
    params: Box<[CType]>,
    /// `None` means the callback's return is VOID — the trampoline must not write into libffi's
    /// result buffer at all (see [`CType::Callback`]'s `ret` doc).
    ret: Option<Box<CType>>,
    fault: *mut Option<HostError>,
}

/// The message a poisoned (stored) callback aborts with. Kept as a `const` so the integration test
/// `tests/ffi_stored_callback.rs` and the docs quote one string.
pub(super) const POISON_MSG: &[u8] =
    b"chezzi FFI: callback invoked after the extern call that received it \
returned; stored/cross-thread callbacks are not supported\n";

/// Same, for a callback invoked on a thread other than the one that made the extern call. Shares the
/// `stored/cross-thread callbacks are not supported` tail so one substring covers both.
const CROSS_THREAD_MSG: &[u8] =
    b"chezzi FFI: callback invoked from a thread other than the one that \
made the extern call; stored/cross-thread callbacks are not supported\n";

/// A PINNED (stored) callback invoked after its `ffi.unpin` poisoned the trampoline. Raw
/// `write(2)` + `abort()` like [`POISON_MSG`]; the pointer is leaked, never freed, because C may
/// still hold it.
const PINNED_POISON_MSG: &[u8] = b"chezzi FFI: pinned callback invoked after ffi.unpin; \
the stored pointer is poisoned and cannot be called\n";

/// A PINNED callback invoked when the current thread has no active extern-call door (an async
/// signal while the VM runs, `atexit`, or a C-spawned thread): pinned callbacks run only during an
/// extern call on the same thread, never by re-entering the VM off a door.
const PINNED_NO_DOOR_MSG: &[u8] = b"chezzi FFI: pinned callback invoked with no active extern \
call on this thread; pinned callbacks run only during an extern call on the same thread\n";

/// `write(2)` the WHOLE buffer, retrying a short count, `EINTR` and `EAGAIN`. Async-signal-safe (no
/// allocation, no lock, no Rust stdio). A single bare `write` loses the message outright on a
/// non-blocking fd 2 (an inherited-`O_NONBLOCK` tty, a CI harness) or on any signal arriving
/// mid-syscall — and the message is the entire value of the abort path.
///
/// The two retryable errnos get SEPARATE budgets, because only one of them sleeps. `EAGAIN` backs
/// off 1 ms per spin, so 2000 spins really is the ~2 s cap it claims. `EINTR` does NOT sleep (the
/// fd is writable; we were merely interrupted), so a shared counter would let a repeating signal —
/// `setitimer`/`SIGPROF`, or the `signal`+`alarm` shape this abort path exists for — burn the whole
/// budget in microseconds of pure syscall churn and return with NOTHING written, leaving a bare
/// SIGABRT and an empty stderr: precisely the failure this retry loop was added to prevent. An
/// `EINTR` that keeps recurring is also cheap to keep retrying, so it gets its own, larger budget.
///
/// ponytail: the `EAGAIN` back-off is a 1 ms sleep instead of `poll(POLLOUT)`. If a stuck reader
/// ever needs to block us for longer, swap the sleep for a `poll`.
pub(super) fn write_all_fd(fd: i32, buf: &[u8]) {
    /// ~2 s at 1 ms per spin.
    const MAX_AGAIN: u32 = 2000;
    /// No sleep on this path, so the bound is on syscall churn, not wall-clock.
    const MAX_INTR: u32 = 100_000;
    let mut off = 0usize;
    let mut again_spins = 0u32;
    let mut intr_spins = 0u32;
    while off < buf.len() {
        // SAFETY: writing `buf.len() - off` bytes from within `buf`'s own allocation to a raw fd.
        let n = unsafe { libc::write(fd, buf[off..].as_ptr() as *const c_void, buf.len() - off) };
        if n > 0 {
            off += n as usize;
            continue;
        }
        if n == 0 {
            return; // cannot happen for a non-empty buffer; treat as a dead fd rather than spin
        }
        let e = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
        if e != libc::EINTR && e != libc::EAGAIN && e != libc::EWOULDBLOCK {
            return; // EPIPE / EBADF / ENOSPC: unrecoverable, the abort below is all that's left
        }
        if e == libc::EINTR {
            intr_spins += 1;
            if intr_spins > MAX_INTR {
                return;
            }
            continue; // writable, just interrupted — retry immediately, do NOT spend the sleep budget
        }
        again_spins += 1;
        if again_spins > MAX_AGAIN {
            return;
        }
        let ts = libc::timespec {
            tv_sec: 0,
            tv_nsec: 1_000_000,
        };
        // SAFETY: async-signal-safe sleep on a stack timespec; no out-param.
        unsafe { libc::nanosleep(&ts, std::ptr::null_mut()) };
    }
}

/// A trampoline that must not re-enter the VM — either its `Cffi::call` already returned (the VM
/// back-pointer is stale) or it fired on a foreign thread. Report and `abort()`.
///
/// `abort` rather than a panic/fault: we are on a C stack (the realistic site is a C signal handler
/// — the W6-8 repro is `signal`/`raise`), unwinding from Rust into a C frame is itself UB, and a
/// panic here would be swallowed by the surrounding `catch_unwind`, whose handler would then write a
/// `HostError` through `ctx.fault` — which points at `Cffi::call`'s `Box<Option<HostError>>`, a HEAP
/// allocation freed when that call returned, so the write lands in freed heap (a use-after-free, not
/// a stack scribble). A second and quieter UB. Raw `write(2)` rather than `eprintln!` because Rust's
/// stdio lock is not async-signal-safe.
///
/// The program's own QUEUED stdout is deliberately DISCARDED here — this path calls nothing but
/// `write(2)` and `abort()`, both async-signal-safe. Draining the streamed sink first (an earlier
/// cut of this fix called `vm::stream::flush_stream`) is not merely unsafe-in-principle, it HANGS:
/// `flush_stream` pushes `Msg::Flush(ack)` on an `mpsc` and blocks on `rx.recv()` with no timeout,
/// and the only thread that can service that message is the stream writer itself. Two deterministic
/// wedges follow. (1) The poisoned trampoline fires ON the writer thread — an async signal
/// (`signal(SIGALRM, h)` + `alarm`, SIGINT from the tty) is delivered to any thread that has not
/// blocked it, and `std::thread::spawn`ed writers inherit an unblocked mask — so it sends a Flush
/// into the queue it is itself the sole consumer of and waits on itself, forever. (2) The writer is
/// parked in `write_all` on a full 64 kB stdout pipe whose reader never drains (`chezzi run p.chz |
/// (sleep 60; cat)`), so the Flush queues behind the stuck write. Either way: no SIGABRT, no exit,
/// no core — strictly worse than the SIGSEGV this whole change exists to replace. `flush_stream`'s
/// own contract says as much (`src/vm/stream.rs`: "Called by `main` AFTER the VM has finished (never
/// from a fiber)"); a C signal handler is further outside that precondition than a fiber is.
/// Separately, its `mpsc::channel()` + `send` both allocate, and glibc `malloc` is not
/// async-signal-safe — re-entering the allocator from a handler that interrupted it self-deadlocks
/// on the arena lock. Losing buffered stdout on a crash is what every other runtime does too
/// (CPython loses it on SIGSEGV/`abort`); the diagnostic itself is never lost, because it goes
/// straight to fd 2 and never touches the queue.
fn callback_poison_abort(msg: &[u8]) -> ! {
    write_all_fd(2, msg);
    std::process::abort()
}

/// The per-thread active extern-call door a pinned trampoline needs to re-enter the engine. Cffi
/// installs one around EVERY `ffi_call` (even one with no callback argument: a pinned pointer C
/// stored earlier, e.g. a `signal` handler fired by `raise`, is invoked from inside that call).
/// It carries the live host pointer and the call's first-fault out-slot; both are valid only while
/// the owning [`ActiveExternGuard`] is on the stack.
struct ActiveExternFrame {
    /// The live `&mut dyn Host` of the extern call, published for the call's duration.
    host: *mut (dyn Host + 'static),
    /// The call's boxed first-fault out-slot (`Cffi::call`'s `callback_fault`), live for the call.
    fault: *mut Option<HostError>,
    /// The OS thread that owns this frame (the one driving `ffi_call`).
    owner: libc::pthread_t,
}

thread_local! {
    /// The top active-extern frame on this OS thread, or null. A raw `Cell<*mut _>` (const-init,
    /// no allocator/lock/destructor) so reading it from a pinned trampoline in a C signal handler
    /// stays async-signal-safe.
    static ACTIVE_EXTERN: std::cell::Cell<*mut ActiveExternFrame> =
        const { std::cell::Cell::new(std::ptr::null_mut()) };
}

/// RAII guard publishing the active-extern frame for one `ffi_call`. Create it on the stack, call
/// [`ActiveExternGuard::activate`] (never move the guard afterwards), and let its `Drop` restore
/// the previous frame on every return / unwind.
pub(super) struct ActiveExternGuard {
    frame: ActiveExternFrame,
    prev: *mut ActiveExternFrame,
}

impl ActiveExternGuard {
    pub(super) fn new(host: *mut (dyn Host + 'static), fault: *mut Option<HostError>) -> Self {
        let prev = ACTIVE_EXTERN.with(|c| c.get());
        ActiveExternGuard {
            frame: ActiveExternFrame {
                host,
                fault,
                // SAFETY: `pthread_self` is async-signal-safe and reads no shared state.
                owner: unsafe { libc::pthread_self() },
            },
            prev,
        }
    }

    /// Publish this guard's frame as the thread's active extern frame. MUST be called only after
    /// the guard sits at its final stack address; moving it afterwards would leave the TLS pointer
    /// stale.
    pub(super) fn activate(&mut self) {
        ACTIVE_EXTERN.with(|c| c.set(&mut self.frame as *mut ActiveExternFrame));
    }
}

impl Drop for ActiveExternGuard {
    fn drop(&mut self) {
        ACTIVE_EXTERN.with(|c| c.set(self.prev));
    }
}

/// Turn a caught callback panic payload into the `HostError` both trampolines stash into the
/// extern call's fault slot.
fn callback_panic_error(payload: Box<dyn std::any::Any + Send>) -> HostError {
    let msg = payload
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "callback panicked".to_string());
    HostError {
        message: format!("callback panicked: {msg}"),
    }
}

/// The libffi closure handler (one shared `extern "C"` fn; the per-callback distinction is the
/// userdata). C calls this with the CIF, a result buffer, the avalue array, and our `TrampolineCtx*`.
/// It reads the C scalar args into [`NativeRet`]s, re-enters the engine via [`Host::invoke_callback`]
/// (keyed by arg index, so no engine `Value` leaks here), and writes the result back. The ENTIRE body
/// is wrapped in `catch_unwind`: a Chezzi fault or a Rust panic must NOT unwind into the C frames —
/// on either, a zeroed result is written (so C unwinds with a defined value) and the error is stashed
/// in `ctx.fault` for `Cffi::call` to re-raise (stronger than ctypes, which swallows to stderr + 0).
///
/// # Safety
/// Invoked only by libffi for a closure prepped with a CIF matching `ctx.params -> ctx.ret` and a
/// `TrampolineCtx*` userdata. `args` is the avalue array (one slot per param), `result` the rvalue
/// buffer (>= register width), `userdata` the `TrampolineCtx*`.
unsafe extern "C" fn callback_trampoline(
    _cif: *mut libffi::raw::ffi_cif,
    result: *mut c_void,
    args: *mut *mut c_void,
    userdata: *mut c_void,
) {
    // The C code that calls back finds its `errno` as it was, whatever the callback did.
    let _errno = super::super::errno::Keep::new();
    // SAFETY: `userdata` is the `TrampolineCtx*` we passed to `ffi_prep_closure_loc`; the cache owns
    // that box for the process/cache lifetime (the signature half) and the activation guard keeps it
    // armed for the duration of the current `ffi_call` (the activation half). `ctx.host` is
    // dereferenced only synchronously inside this call, while the original `&mut dyn Host` is live.
    let ctx = unsafe { &*(userdata as *const TrampolineCtx) };
    // POISON GUARD — FIRST, before every other field is touched. Once `Cffi::call` returned, its
    // activation guard cleared `armed` and returned this entry to the cache idle pool; `host` is
    // stale, and `fault` into a freed heap slot, so reading ANY of them (or entering `catch_unwind`,
    // whose error path writes through `fault`) would be UB. This is the whole W6-8 fix: a stored
    // callback aborts loudly instead of executing freed memory.
    //
    // TWO checks, because one cannot cover both threads:
    //  * `armed` (Acquire, pairing with both `Release` stores) is exact on the calling thread —
    //    program order means a post-return invocation ALWAYS sees `false`. Off-thread it is merely
    //    race-FREE: a foreign reader may still observe a stale `true` around the poison store.
    //  * the owner-thread check closes exactly that hole, and needs no synchronisation of its own
    //    (`owner` is write-once, before C ever sees the code pointer). The callback contract is
    //    same-thread-during-the-call, so any other thread is unsupported by construction — that also
    //    covers a C library that hands the pointer to its own worker thread WHILE the call runs.
    if !ctx.armed.load(Ordering::Acquire) {
        callback_poison_abort(POISON_MSG);
    }
    // SAFETY: `pthread_self`/`pthread_equal` are async-signal-safe and read no shared state.
    if unsafe { libc::pthread_equal(libc::pthread_self(), ctx.owner) } == 0 {
        callback_poison_abort(CROSS_THREAD_MSG);
    }
    // SAFETY: `armed` was true and we are the owning thread, so `Cffi::call` has not returned and
    // `host` (a plain `Copy` raw pointer, published by the `Release` store) is live.
    // (`abort`, not `expect`: unreachable, but a panic HERE would unwind into the C frame — the one
    // thing this whole path exists to prevent.)
    let host_ptr = match ctx.host {
        Some(p) => p,
        None => callback_poison_abort(POISON_MSG),
    };
    // The signature is owned by the cache entry for its whole lifetime.
    let params: &[CType] = &ctx.params;
    // `None` means the callback's return is VOID.
    let ret_ct: Option<&CType> = ctx.ret.as_deref();
    // Every write into libffi's result buffer for this call MUST go through this closure: a void
    // callback (`ret_ct: None`) writes NOTHING — libffi documents that buffer as garbage for a void
    // closure. One closure, one gate, for all four outcomes below (already-faulted short-circuit,
    // ok, host-error, panic).
    let write = |v: &NativeRet| {
        if let Some(ct) = ret_ct {
            // SAFETY: `result` is libffi's rvalue buffer (>= register width, aligned); `ct` is the
            // declared return width.
            unsafe { write_c_result(result, ct, v) };
        }
    };

    // TICKET-060: this extern call is already doomed once a fault is stashed -- its error is
    // re-raised when `ffi_call` returns -- but C does not know that and keeps calling (libc `qsort`
    // performs 15 comparisons for a 10-element input, not 1). No Chezzi code may run after the FIRST
    // fault, so short-circuit here with a zeroed result. C's own loop still runs regardless: Chezzi
    // cannot unwind through C frames the way Go cgo does, so only the Chezzi side of it stops.
    // SAFETY: `ctx.fault` is live per the `armed` + owner-thread guards above; only the owning thread
    // touches it.
    if unsafe { (*ctx.fault).is_some() } {
        write(&NativeRet::Int(0));
        return;
    }

    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
        || -> Result<NativeRet, HostError> {
            // Read each incoming C arg into a NativeRet; a `str` arg copies its C string (NULL /
            // non-UTF-8 is a fault that takes the existing callback fault path, never a panic).
            let mut native_args: Vec<NativeRet> = Vec::with_capacity(params.len());
            for (i, p) in params.iter().enumerate() {
                // SAFETY: `args` is libffi's avalue array with `params.len()` slots; slot `i`
                // points at a C value of width matching `p` (the CIF was built from these same
                // param types).
                let slot = unsafe { *args.add(i) } as *const c_void;
                native_args.push(unsafe { read_c_arg(slot, p, i)? });
            }
            // SAFETY: `host_ptr` (resolved by the poison guard above) is the raw pointer captured as
            // the FINAL use of the `&mut dyn Host` param (after every `host.arg_*` read), so no
            // later reborrow has invalidated it. `armed` + the owner-thread check mean `Cffi::call`
            // has not returned yet AND we are its thread, so the trampoline is firing synchronously
            // inside that same `ffi_call` while the borrow is dormant one frame up; no other alias
            // is active.
            let host: &mut dyn Host = unsafe { &mut *host_ptr };
            // TICKET-218 — the callback's return crosses into C: a width return must fit, or it
            // takes the fault path below (zeroed result, first fault re-raised).
            host.invoke_callback(ctx.arg_index, &native_args)
                .and_then(|v| match ret_ct {
                    Some(ct) => ct.check_fits(&v).map(|()| v),
                    None => Ok(v),
                })
        },
    ));

    match outcome {
        Ok(Ok(v)) => {
            write(&v);
        }
        Ok(Err(host_err)) => {
            // Zero the result so C unwinds with a defined value.
            write(&NativeRet::Int(0));
            // SAFETY: `ctx.fault` points into `Cffi::call`'s live `Box<Option<HostError>>` out-slot
            // (heap, freed when that call returns — the poison guard above is what keeps a
            // post-return invocation from writing through it).
            // TICKET-060: the FIRST fault is the one re-raised -- don't overwrite an existing one.
            unsafe {
                if (*ctx.fault).is_none() {
                    *ctx.fault = Some(host_err);
                }
            }
        }
        Err(panic_payload) => {
            // Zero the result so C unwinds with a defined value (no panic into C frames).
            write(&NativeRet::Int(0));
            let err = callback_panic_error(panic_payload);
            // SAFETY: as above — the boxed fault out-slot is live for the duration of the call.
            // TICKET-060: the FIRST fault is the one re-raised -- don't overwrite an existing one.
            unsafe {
                if (*ctx.fault).is_none() {
                    *ctx.fault = Some(err);
                }
            }
        }
    }
}

/// The userdata a PINNED callback trampoline closes over. Unlike [`TrampolineCtx`] it has NO
/// per-call host/fault/arg-index: a pinned callback may fire during a LATER extern call on the
/// same thread, so it reads the live host and fault slot from the thread-local
/// [`ActiveExternFrame`] at invocation time. `params`/`ret` are owned copies at stable heap
/// addresses for the process lifetime (the closure/Cif/ctx are never freed — C may still hold the
/// code pointer after `ffi.unpin`).
struct PinnedTrampolineCtx {
    pin_id: u64,
    params: Box<[CType]>,
    ret: Option<Box<CType>>,
    /// Set by `poison_pin` when `ffi.unpin` releases the pin. Checked FIRST on every invocation;
    /// true aborts with [`PINNED_POISON_MSG`] before touching host/fault/TLS.
    poisoned: AtomicBool,
}

/// The libffi closure handler for a pinned callback. Checks the poison flag, then the thread's
/// active extern door (off-thread / no-door aborts with [`PINNED_NO_DOOR_MSG`]), then reads the C
/// args and re-enters the engine via [`Host::invoke_pinned_callback`], writing the result and
/// stashing the first fault into the ACTIVE extern call's fault out-slot so that call re-raises it.
///
/// # Safety
/// Invoked only by libffi for a closure prepped with a CIF matching `ctx.params -> ctx.ret` and a
/// `PinnedTrampolineCtx*` userdata.
unsafe extern "C" fn pinned_callback_trampoline(
    _cif: *mut libffi::raw::ffi_cif,
    result: *mut c_void,
    args: *mut *mut c_void,
    userdata: *mut c_void,
) {
    // The C code that calls back finds its `errno` as it was, whatever the callback did.
    let _errno = super::super::errno::Keep::new();
    // SAFETY: `userdata` is the boxed PinnedTrampolineCtx kept alive for the process lifetime by
    // the pinned trampoline registry (never freed, even on unpin).
    let ctx = unsafe { &*(userdata as *const PinnedTrampolineCtx) };
    // POISON FIRST: after ffi.unpin the pin's trampoline is deliberately leaked (C may still hold
    // this code pointer), so only the ctx's own flag tells us it must not be called.
    if ctx.poisoned.load(Ordering::Acquire) {
        callback_poison_abort(PINNED_POISON_MSG);
    }
    // The active extern door is per-thread: null means this thread has no extern call in progress
    // (an async signal outside a call, atexit, or a foreign thread) — abort before touching any
    // host/fault pointer.
    let frame_ptr = ACTIVE_EXTERN.with(|c| c.get());
    if frame_ptr.is_null() {
        callback_poison_abort(PINNED_NO_DOOR_MSG);
    }
    // SAFETY: `frame_ptr` was published by an ActiveExternGuard that is live on this stack while
    // we are inside its `ffi_call` (the guard's Drop clears it on return). Only the owning thread
    // touches the frame; a foreign thread's TLS is null, and the owner check is defence in depth.
    let frame = unsafe { &*frame_ptr };
    if unsafe { libc::pthread_equal(libc::pthread_self(), frame.owner) } == 0 {
        callback_poison_abort(PINNED_NO_DOOR_MSG);
    }
    let params: &[CType] = &ctx.params;
    let ret_ct: Option<&CType> = ctx.ret.as_deref();
    let write = |v: &NativeRet| {
        if let Some(ct) = ret_ct {
            // SAFETY: `result` is libffi's rvalue buffer (>= register width, aligned); `ct` is the
            // declared return width.
            unsafe { write_c_result(result, ct, v) };
        }
    };
    // Once this extern call has a fault stashed, its error is re-raised when `ffi_call` returns; C
    // keeps calling the stored pointer regardless, so no Chezzi code may run after the FIRST fault.
    // SAFETY: `frame.fault` points into the live `Cffi::call` frame's boxed out-slot.
    if unsafe { (*frame.fault).is_some() } {
        write(&NativeRet::Int(0));
        return;
    }
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
        || -> Result<NativeRet, HostError> {
            let mut native_args: Vec<NativeRet> = Vec::with_capacity(params.len());
            for (i, p) in params.iter().enumerate() {
                // SAFETY: `args` is libffi's avalue array with `params.len()` slots; slot `i` points at
                // a C value of width matching `p` (the CIF was built from these same param types).
                let slot = unsafe { *args.add(i) } as *const c_void;
                native_args.push(unsafe { read_c_arg(slot, p, i)? });
            }
            // SAFETY: `frame.host` is the live `&mut dyn Host` of the enclosing extern call (captured
            // as its final use before `ffi_call`), and we are synchronously inside that call's
            // `ffi_call` on its own thread with no active alias.
            let host: &mut dyn Host = unsafe { &mut *frame.host };
            host.invoke_pinned_callback(ctx.pin_id, &native_args)
                .and_then(|v| match ret_ct {
                    Some(ct) => ct.check_fits(&v).map(|()| v),
                    None => Ok(v),
                })
        },
    ));
    match outcome {
        Ok(Ok(v)) => write(&v),
        Ok(Err(host_err)) => {
            write(&NativeRet::Int(0));
            // TICKET-060: first fault wins; later invocations only see a zeroed result.
            // SAFETY: `frame.fault` is the live boxed out-slot of the active extern call.
            unsafe {
                if (*frame.fault).is_none() {
                    *frame.fault = Some(host_err);
                }
            }
        }
        Err(panic_payload) => {
            write(&NativeRet::Int(0));
            let err = callback_panic_error(panic_payload);
            unsafe {
                if (*frame.fault).is_none() {
                    *frame.fault = Some(err);
                }
            }
        }
    }
}

/// The process-global registry of pinned callback trampolines: one entry per `ffi.pin` id, keyed
/// by the pin id with its first C signature stored for a mismatch check. Entries are NEVER freed
/// (even after `ffi.unpin` poisons them): C may still hold the code pointer, and a poisoned
/// trampoline is what makes a later call abort loudly instead of a use-after-free.
pub(super) struct PinnedTrampoline {
    _handle: *mut libffi::raw::ffi_closure,
    code: *mut c_void,
    _cif: Box<Cif>,
    ctx: Box<PinnedTrampolineCtx>,
    /// The first C callback signature this pin was used with; reusing the same pin for a different
    /// signature is rejected recoverably rather than passing C a code pointer with the wrong ABI.
    signature: CType,
}

// SAFETY: entries live behind the pinned registry's mutex; their raw closure/code pointers and
// `ffi_cif` are only invoked by libffi from C on a thread with an active extern door (the
// trampoline checks its own poison + the thread-local frame), never by a thread moving the box.
unsafe impl Send for PinnedTrampoline {}

/// One pin's registry slot: a tombstone created by `poison_pin` even when no trampoline exists yet
/// (so an unpin racing the first extern call cannot be missed), plus the one pinned trampoline.
pub(super) struct PinnedSlot {
    pub(super) trampoline: Option<Box<PinnedTrampoline>>,
    poisoned: bool,
}

pub(super) type PinnedCache = HashMap<u64, PinnedSlot>;

static PINNED_CALLBACKS: OnceLock<Mutex<PinnedCache>> = OnceLock::new();

pub(super) fn pinned_callback_registry() -> &'static Mutex<PinnedCache> {
    PINNED_CALLBACKS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// `ffi.unpin`'s cffi half: poison every pinned trampoline created for `pin_id`, or record a
/// tombstone when none exists yet (the later extern call then faults instead of building a live
/// trampoline for an unpinned id). Any later C invocation of a stored pointer aborts with
/// [`PINNED_POISON_MSG`]. The trampoline is leaked, never freed (C may still hold its code
/// pointer). Idempotent for an already-poisoned pin id.
pub fn poison_pin(pin_id: u64) {
    let mut registry = pinned_callback_registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let slot = registry.entry(pin_id).or_insert_with(|| PinnedSlot {
        trampoline: None,
        poisoned: false,
    });
    slot.poisoned = true;
    if let Some(entry) = &slot.trampoline {
        entry.ctx.poisoned.store(true, Ordering::Release);
    }
}

/// Resolve (or build) the process-lifetime trampoline for the pinned callback `pin_id` at extern
/// callback argument `arg_index` of `fn_name`, returning its libffi code pointer. A second extern
/// call reusing the same pin with a DIFFERENT C callback signature is a recoverable error.
pub(super) fn acquire_pinned_trampoline(
    pin_id: u64,
    params: &[CType],
    ret: Option<&CType>,
    arg_index: usize,
    fn_name: &str,
) -> Result<*mut c_void, HostError> {
    let signature = CType::Callback {
        params: params.to_vec(),
        ret: ret.cloned().map(Box::new),
    };
    let mut registry = pinned_callback_registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(slot) = registry.get_mut(&pin_id) {
        if slot.poisoned {
            return Err(HostError {
                message: format!(
                    "pinned callback argument {arg_index} to '{fn_name}': this callback is no \
                     longer pinned (ffi.unpin ran before its trampoline was built)"
                ),
            });
        }
        if let Some(entry) = &slot.trampoline {
            if entry.signature != signature {
                return Err(HostError {
                    message: format!(
                        "pinned callback argument {arg_index} to '{fn_name}' has a different C \
                         callback signature than an earlier extern call used for the same pin; a \
                         pinned callback keeps one signature"
                    ),
                });
            }
            return Ok(entry.code);
        }
    }
    let mut ctx = Box::new(PinnedTrampolineCtx {
        pin_id,
        params: params.to_vec().into_boxed_slice(),
        ret: ret.cloned().map(Box::new),
        poisoned: AtomicBool::new(false),
    });
    let cb_cif = Box::new(Cif::new(
        params.iter().map(|p| p.ffi_type()),
        match ret {
            Some(r) => r.ffi_type(),
            None => Type::void(),
        },
    ));
    let mut code: *mut c_void = std::ptr::null_mut();
    // SAFETY: same raw closure allocation as the sync cache path — `closure_alloc` writes `code`
    // and returns the handle, or NULL having written nothing.
    let handle = unsafe {
        libffi::raw::ffi_closure_alloc(std::mem::size_of::<libffi::raw::ffi_closure>(), &mut code)
    } as *mut libffi::raw::ffi_closure;
    if handle.is_null() || code.is_null() {
        if !handle.is_null() {
            // SAFETY: allocated just above and never handed to C.
            unsafe { libffi::low::closure_free(handle) };
        }
        return Err(HostError {
            message: format!(
                "cannot allocate a pinned callback trampoline for argument {arg_index} to \
                 '{fn_name}': the FFI closure pool is exhausted"
            ),
        });
    }
    // SAFETY: `handle`/`code` are a fresh closure pair; `cb_cif` is the callback's CIF kept alive in
    // the entry; `pinned_callback_trampoline` matches libffi's `RawCallback`; `&mut *ctx` is the
    // live boxed userdata (kept alive for the process lifetime behind its `Box`).
    let status = unsafe {
        libffi::raw::ffi_prep_closure_loc(
            handle,
            cb_cif.as_raw_ptr(),
            Some(pinned_callback_trampoline),
            &mut *ctx as *mut PinnedTrampolineCtx as *mut c_void,
            code,
        )
    };
    if status != libffi::raw::ffi_status_FFI_OK {
        // SAFETY: free the just-allocated closure before bailing (no call used it).
        unsafe { libffi::low::closure_free(handle) };
        return Err(HostError {
            message: format!(
                "failed to build pinned callback trampoline for argument {arg_index} to '{fn_name}'"
            ),
        });
    }
    let trampoline = Some(Box::new(PinnedTrampoline {
        _handle: handle,
        code,
        _cif: cb_cif,
        ctx,
        signature,
    }));
    match registry.get_mut(&pin_id) {
        Some(slot) => slot.trampoline = trampoline,
        None => {
            registry.insert(
                pin_id,
                PinnedSlot {
                    trampoline,
                    poisoned: false,
                },
            );
        }
    }
    Ok(code)
}

/// The trampoline cache key: one cached closure per `(stable Chezzi callback identity, C
/// signature, owner OS thread)`. The identity is a process-unique token from [`next_callback_id`],
/// interned in the VM's run-shared rooted callback table — never a bare `GcRef` slot (which the
/// collector could reuse after a sweep).
#[derive(Clone, PartialEq, Eq, Hash)]
struct CallbackKey {
    identity: CallbackId,
    signature: CType,
    owner_thread: usize,
}

/// Process-global cache of callback trampolines, keyed by [`CallbackKey`]. Entries live for the
/// cache/process lifetime (the same lifetime as the VM's callback-root table); an idle entry is
/// reused, and a nested call that needs an entry already `in_use` allocates a second one rather
/// than mutating the live activation.
type CallbackCache = HashMap<CallbackKey, Vec<Box<CallbackClosure>>>;

static CACHED_CALLBACKS: OnceLock<Mutex<CallbackCache>> = OnceLock::new();

fn callback_cache() -> &'static Mutex<CallbackCache> {
    CACHED_CALLBACKS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// One libffi closure cached for one callback identity/signature/thread: the allocated closure
/// handle and code pointer, the boxed CIF (libffi reads through it whenever the closure is
/// invoked), the boxed [`TrampolineCtx`] userdata, and the per-activation `in_use` flag.
pub(super) struct CallbackClosure {
    handle: *mut libffi::raw::ffi_closure,
    code: *mut c_void,
    pub(super) _cif: ManuallyDrop<Box<Cif>>,
    // The signature half is fixed; the activation half is patched by `CallbackActivation` before
    // `armed` is set and read by libffi during the call via the userdata pointer.
    ctx: ManuallyDrop<Box<TrampolineCtx>>,
    key: CallbackKey,
    /// True while an extern call has acquired this cached entry; a nested callback re-entry on the
    /// same thread allocates another entry rather than reusing a live activation.
    in_use: bool,
    /// Whether this trampoline has ever been armed (C could have seen its code pointer). A
    /// never-armed allocation is still freed on drop; an ever-armed one is disarmed and leaked.
    ever_armed: bool,
}

// NOTE: `_cif` is `ManuallyDrop<Box<Cif>>`, NOT `Cif`. `ffi_prep_closure_loc` stores a raw pointer to the `Cif`'s
// inner `ffi_cif`; libffi dereferences it when C later invokes the closure. A by-value `Cif` here
// would be MOVED (into this struct, then into the cache `Vec`, which can reallocate), relocating
// the `ffi_cif` and dangling that stored pointer → `classify_argument` reads freed memory →
// SIGSEGV (manifests only under some memory layouts — it slipped past the goldens). The `Box` pins
// the `ffi_cif` at a stable heap address across every move, exactly like `ctx` above.

// SAFETY: a cached entry lives behind `callback_cache()`'s mutex. Its raw handle/code pointers and
// `ffi_cif` are read only by libffi during an `ffi_call` on the entry's owner thread (the cache key
// includes that thread, and `in_use` gives one activation per thread), never by a thread that merely
// moves the boxed entry under the cache lock.
unsafe impl Send for CallbackClosure {}

impl Drop for CallbackClosure {
    /// A never-armed allocation (built for a call that never reached C) still FREES its closure,
    /// CIF and ctx so a recoverable retry loop cannot grow the pool. A trampoline ARMED at least
    /// once may have its code pointer stored by C: disarm it and LEAK the allocation (the
    /// `ffi_closure` handle, CIF and ctx) rather than leaving freed memory for a later C
    /// invocation (gaps.md **W6-8**). Cached entries themselves are kept for the cache lifetime; a
    /// later explicit release/poison path handles deliberate unpin.
    fn drop(&mut self) {
        if !self.ever_armed {
            // Never armed → `ffi_call` never ran → free everything, no leak.
            // SAFETY: `handle` came from `ffi_closure_alloc` and is freed exactly once (here); no C
            // code holds the code pointer, since the extern call never happened.
            unsafe { libffi::low::closure_free(self.handle) };
            // SAFETY: both `ManuallyDrop` fields are live and dropped exactly once (this is the only
            // `Drop` for them), after the closure that referenced them is gone.
            unsafe {
                ManuallyDrop::drop(&mut self._cif);
                ManuallyDrop::drop(&mut self.ctx);
            }
            return;
        }
        // Ever armed: C may have stored the code pointer. Poison (disarm) and leak.
        self.ctx.armed.store(false, Ordering::Release);
    }
}

/// Acquire the cached trampoline for `(identity, signature, owner thread)`, reusing an idle entry
/// or building one. Marks it `in_use` and reports whether the entry was freshly allocated (an
/// unarmed fresh entry is freed rather than cached on release). The returned
/// [`CallbackActivation`] disarms and returns it to idle on drop. `arg_index` is part of the
/// per-call activation, not the cache key, because the same closure/signature may sit at a
/// different position in another extern call.
pub(super) fn acquire_callback_trampoline(
    identity: CallbackId,
    params: &[CType],
    ret: Option<&CType>,
    owner: libc::pthread_t,
    arg_index: usize,
    fn_name: &str,
) -> Result<(*mut CallbackClosure, bool), HostError> {
    let key = CallbackKey {
        identity,
        signature: CType::Callback {
            params: params.to_vec(),
            ret: ret.cloned().map(Box::new),
        },
        owner_thread: owner as usize,
    };
    let mut cache = callback_cache().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(entries) = cache.get_mut(&key)
        && let Some(entry) = entries.iter_mut().find(|e| !e.in_use)
    {
        entry.in_use = true;
        entry.ctx.arg_index = arg_index;
        return Ok((&mut **entry as *mut CallbackClosure, false));
    }
    let mut ctx = Box::new(TrampolineCtx {
        armed: AtomicBool::new(false),
        owner,
        host: None,
        arg_index,
        params: params.to_vec().into_boxed_slice(),
        ret: ret.cloned().map(Box::new),
        fault: std::ptr::null_mut(),
    });
    // The closure's own CIF (callback signature). `Box` it so the `ffi_cif` stays at a stable
    // address across moves into the cache's `Vec` (see the NOTE above).
    let cb_cif = Box::new(Cif::new(
        params.iter().map(|p| p.ffi_type()),
        match ret {
            Some(r) => r.ffi_type(),
            None => Type::void(),
        },
    ));
    // NOT `libffi::low::closure_alloc()`: on failure `ffi_closure_alloc` returns NULL WITHOUT
    // writing the code pointer, and that wrapper `assume_init()`s the still-uninitialised slot
    // (uninit read = UB) and hands back a NULL handle `ffi_prep_closure_loc` then writes through
    // (NULL-deref SIGSEGV). Exhausting the exec-closure pool is REACHABLE when a program creates
    // many distinct closures (one cached trampoline per identity/signature/thread), so the NULL
    // must become a clean, recoverable Chezzi error instead of a crash.
    let mut code: *mut c_void = std::ptr::null_mut();
    // SAFETY: the libffi entry point `low::closure_alloc` wraps; it writes `code` and returns the
    // writable closure handle, or returns NULL having written nothing.
    let handle = unsafe {
        libffi::raw::ffi_closure_alloc(std::mem::size_of::<libffi::raw::ffi_closure>(), &mut code)
    } as *mut libffi::raw::ffi_closure;
    if handle.is_null() || code.is_null() {
        if !handle.is_null() {
            // SAFETY: allocated just above and never handed to C.
            unsafe { libffi::low::closure_free(handle) };
        }
        return Err(HostError {
            message: format!(
                "cannot allocate a callback trampoline for argument {arg_index} to '{fn_name}': \
                 the FFI closure pool is exhausted (each distinct closure/signature/thread \
                 caches one trampoline — see gaps.md W6-8)"
            ),
        });
    }
    // SAFETY: `handle`/`code` are a fresh closure pair from `ffi_closure_alloc`; `cb_cif` is the
    // callback's CIF (kept alive in `CallbackClosure`); `callback_trampoline` matches libffi's
    // `RawCallback` shape; `&mut *ctx` is the live boxed userdata (also kept alive, address stable
    // behind the `Box`).
    let status = unsafe {
        libffi::raw::ffi_prep_closure_loc(
            handle,
            cb_cif.as_raw_ptr(),
            Some(callback_trampoline),
            &mut *ctx as *mut TrampolineCtx as *mut c_void,
            code,
        )
    };
    if status != libffi::raw::ffi_status_FFI_OK {
        // SAFETY: free the just-allocated closure before bailing (no call used it).
        unsafe { libffi::low::closure_free(handle) };
        // `ctx`/`cb_cif` drop normally as never-armed boxes.
        return Err(HostError {
            message: format!(
                "failed to build callback trampoline for argument {arg_index} to '{fn_name}'"
            ),
        });
    }
    let entry = Box::new(CallbackClosure {
        handle,
        code,
        _cif: ManuallyDrop::new(cb_cif),
        ctx: ManuallyDrop::new(ctx),
        key: key.clone(),
        in_use: true,
        ever_armed: false,
    });
    let ptr = &*entry as *const CallbackClosure as *mut CallbackClosure;
    cache.entry(key).or_default().push(entry);
    Ok((ptr, true))
}

/// One active activation of a cached callback trampoline. Drop disarms it (so a stored code
/// pointer invoked after the extern call still aborts with [`POISON_MSG`]) and returns the entry
/// to the cache's idle pool. Keeping arm/disarm separate from the cache-owned closure lifetime is
/// what lets repeated calls with one closure/signature/thread reuse one trampoline.
pub(super) struct CallbackActivation {
    pub(super) entry: *mut CallbackClosure,
    /// The entry was allocated by this activation (not reused from the idle pool). If it is still
    /// never-armed at release, it is removed from the cache and dropped (freeing its allocation)
    /// instead of staying cached: a failed marshal attempt must not grow the pool per distinct
    /// closure identity.
    pub(super) fresh: bool,
}

impl CallbackActivation {
    /// Publish this activation's per-call host pointer, arg index, fault out-slot and `armed` flag.
    /// SAFETY: called by the extern call on the entry's owner thread; the entry is `in_use` and
    /// disarmed, and `host`/`fault` stay live until the guard drops after `ffi_call` returns.
    pub(super) unsafe fn arm(
        &mut self,
        host: *mut (dyn Host + 'static),
        fault: *mut Option<HostError>,
    ) {
        // SAFETY: `self.entry` is the live cache entry acquired for this activation; no other
        // activation of it exists (`in_use`), and it is disarmed.
        let entry = unsafe { &mut *self.entry };
        entry.ctx.host = Some(host);
        entry.ctx.fault = fault;
        entry.ever_armed = true;
        entry.ctx.armed.store(true, Ordering::Release);
    }

    /// The libffi code pointer to pass C for this callback argument.
    pub(super) fn code(&self) -> *mut c_void {
        // SAFETY: `self.entry` is the live cache entry acquired for this activation.
        unsafe { (*self.entry).code }
    }
}

impl Drop for CallbackActivation {
    fn drop(&mut self) {
        // SAFETY: `self.entry` is a live cache entry acquired by this guard; no other activation of
        // it exists, and the extern call on its owner thread has returned. Disarm FIRST so a stored
        // code pointer invoked after this sees `false` and aborts with POISON_MSG; then clear the
        // activation pointers (only read while armed) and return the entry to idle.
        let entry = unsafe { &mut *self.entry };
        entry.ctx.armed.store(false, Ordering::Release);
        entry.ctx.host = None;
        entry.ctx.fault = std::ptr::null_mut();
        let ever_armed = entry.ever_armed;
        let key = entry.key.clone();
        let ptr = self.entry;
        let mut cache = callback_cache().lock().unwrap_or_else(|e| e.into_inner());
        let Some(entries) = cache.get_mut(&key) else {
            return;
        };
        if let Some(pos) = entries
            .iter()
            .position(|candidate| std::ptr::eq(&**candidate as *const CallbackClosure, ptr))
        {
            if !ever_armed && self.fresh {
                // Never armed and never cached before → free it (CallbackClosure::drop frees an
                // unarmed allocation), so a recover retry loop that never reaches C does not grow
                // the cache.
                drop(entries.remove(pos));
            } else {
                entries[pos].in_use = false;
            }
        }
    }
}

/// How many cached trampoline entries exist for `identity` (unit tests only: proves reuse and
/// per-closure key separation).
#[cfg(test)]
pub(super) fn cached_callback_entries(identity: CallbackId) -> usize {
    let cache = callback_cache().lock().unwrap_or_else(|e| e.into_inner());
    cache
        .iter()
        .filter(|(k, _)| k.identity == identity)
        .map(|(_, v)| v.len())
        .sum()
}
