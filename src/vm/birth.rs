//! VM threads that are still being born. `Builder::spawn` returns before the child maps its signal
//! stack, and a child that finds no memory for it aborts the process. So a C call, which may cap the
//! process's memory (`setrlimit`), waits until no VM thread is in that state.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};

static BIRTHS: AtomicUsize = AtomicUsize::new(0);
/// Held for the write that ends a birth, so a waiter cannot miss it.
static LOCK: Mutex<()> = Mutex::new(());
static OVER: Condvar = Condvar::new();

fn lock() -> MutexGuard<'static, ()> {
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// One thread being born: its spawner makes this and moves it into the thread's closure, which drops
/// it first. A thread the OS refuses drops it with the closure.
pub(super) struct Birth(());

impl Birth {
    pub(super) fn begin() -> Self {
        BIRTHS.fetch_add(1, Ordering::Relaxed);
        Birth(())
    }
}

impl Drop for Birth {
    fn drop(&mut self) {
        let _g = lock();
        BIRTHS.fetch_sub(1, Ordering::Release);
        OVER.notify_all();
    }
}

/// Wait until no VM thread is being born; one load when none is.
pub(super) fn wait_all() {
    if BIRTHS.load(Ordering::Acquire) > 0 {
        let _g = OVER
            .wait_while(lock(), |()| BIRTHS.load(Ordering::Acquire) > 0)
            .unwrap_or_else(|e| e.into_inner());
    }
}

#[cfg(test)]
mod tests {
    use super::{Birth, wait_all};
    use std::sync::atomic::{AtomicBool, Ordering};

    /// `wait_all` returns only after the thread has dropped its [`Birth`].
    #[test]
    fn wait_all_waits_for_a_thread_being_born() {
        static BORN: AtomicBool = AtomicBool::new(false);
        let birth = Birth::begin();
        let child = std::thread::spawn(move || {
            for _ in 0..1000 {
                std::thread::yield_now();
            }
            BORN.store(true, Ordering::Release);
            drop(birth);
        });
        wait_all();
        assert!(BORN.load(Ordering::Acquire));
        child.join().expect("child");
    }
}
