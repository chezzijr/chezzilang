//! The `errno` of this thread: what a C call left in it ([`of_call`]), and code that must not change
//! it ([`Keep`]).

use std::ffi::c_int;

#[cfg(target_os = "linux")]
fn location() -> *mut c_int {
    // SAFETY: it has no precondition.
    unsafe { libc::__errno_location() }
}

#[cfg(not(target_os = "linux"))]
fn location() -> *mut c_int {
    // SAFETY: as above.
    unsafe { libc::__error() }
}

/// Run `call` with `errno` 0, and give what it left there. Go's cgo does the same for `r, err := C.f()`.
pub(super) fn of_call<T>(call: impl FnOnce() -> T) -> (T, c_int) {
    // SAFETY: `errno` is this thread's own.
    unsafe { *location() = 0 };
    let r = call();
    // SAFETY: as above.
    (r, unsafe { *location() })
}

/// Puts `errno` back as it was when this value drops. Async-signal-safe.
pub(super) struct Keep(c_int);

impl Keep {
    pub(super) fn new() -> Keep {
        // SAFETY: `errno` is this thread's own.
        Keep(unsafe { *location() })
    }
}

impl Drop for Keep {
    fn drop(&mut self) {
        // SAFETY: as above.
        unsafe { *location() = self.0 };
    }
}
