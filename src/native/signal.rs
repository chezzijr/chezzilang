//! `std.signal` — wait for, ignore and send OS signals. This file is the one owner of the process's
//! signal state: which channels asked for a signal, which signals the program ignores, and how many
//! `process.call`s run. `State::apply` computes a signal's action from the three; nothing else
//! calls `sigaction`.
//!
//! The way of a signal to a channel: the OS runs [`on_signal`] on some thread, which writes the
//! number to one socket pair; one thread ([`deliver`]) reads it and writes to the socket of each
//! subscriber; the daemon task in `std/signal/mod.chz` reads that socket through the netpoller and does
//! `try_send`. A program that waits for a signal waits on a socket, so the scheduler needs no rule
//! of its own for it.
//!
//! `std.signal` offers an enum, which a native module cannot declare, so it is a plain file, and the
//! natives are the internal module `std._signal`.
//!
//! A child gets no handler (`exec` drops it) but keeps an ignored signal, as in Go.

use super::fd::{Backing, socket_ret};
use super::socket_fd::StreamFd;
use super::{Host, HostError, Kind, NativeFn, NativeRet, errno, expect_args, result_of};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::c_int;
use std::io::{Error, ErrorKind, Read, Result, Write};
use std::os::fd::IntoRawFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::ExitStatusExt;
use std::process::ExitStatus;
use std::sync::atomic::{AtomicI32, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

/// The variants of `Signal` in `std/signal/_names.chz` and their numbers here (they differ per OS).
const SIGNALS: &[(&str, c_int)] = &[
    ("HUP", libc::SIGHUP),
    ("INT", libc::SIGINT),
    ("QUIT", libc::SIGQUIT),
    ("TERM", libc::SIGTERM),
    ("KILL", libc::SIGKILL),
    ("USR1", libc::SIGUSR1),
    ("USR2", libc::SIGUSR2),
    ("WINCH", libc::SIGWINCH),
    ("STOP", libc::SIGSTOP),
    ("CONT", libc::SIGCONT),
    ("TSTP", libc::SIGTSTP),
];

/// The terminal's two "end this" signals, which a running `process.call` leaves to the child.
const CALL_SIGNALS: [c_int; 2] = [libc::SIGINT, libc::SIGQUIT];

/// How often the handler ran, per signal number. Every number of [`SIGNALS`] is below 32.
static SEEN: [AtomicU32; 32] = [const { AtomicU32::new(0) }; 32];

/// This process, set before the handler is. A forked child that has not run `exec` yet has the
/// handler and another pid.
static PID: AtomicI32 = AtomicI32::new(0);

/// The write end the handler uses, or -1 while no channel was ever asked for. Never closed.
static WAKE: AtomicI32 = AtomicI32::new(-1);

/// The handlers that run now, the signals they put on the socket, and those that [`deliver`] handed
/// on. They tell [`take_away`] when every caught signal has arrived.
static HANDLING: AtomicUsize = AtomicUsize::new(0);
static CAUGHT: AtomicUsize = AtomicUsize::new(0);
static DELIVERED: AtomicUsize = AtomicUsize::new(0);

/// Held by the one [`take_away`] that runs. Taken before `STATE`, never inside it.
static TAKING: Mutex<()> = Mutex::new(());

static STATE: Mutex<State> = Mutex::new(State {
    subscribers: Vec::new(),
    leaving: Vec::new(),
    ignored: BTreeSet::new(),
    calls: 0,
    fatal: None,
    original: BTreeMap::new(),
});

struct State {
    subscribers: Vec<Subscriber>,
    /// What [`take_away`] takes from the subscribers: they still get a signal caught before it.
    leaving: Vec<Subscriber>,
    /// The signals the program ignores.
    ignored: BTreeSet<c_int>,
    /// The running `process.call`s.
    calls: usize,
    /// The signal that this process is about to end itself with.
    fatal: Option<c_int>,
    /// The action each touched signal had when the process started.
    original: BTreeMap<c_int, libc::sigaction>,
}

struct Subscriber {
    /// Each signal, with the byte that means it on `sock`: its place in the list of the `notify`.
    signals: Vec<(c_int, u8)>,
    /// Shared with the subscriber's part in `State::leaving`. The last one closes it.
    sock: Arc<UnixStream>,
}

impl Subscriber {
    /// Hand `sig` over, if it is one of this subscriber's. `false`: the reader is gone (its run is
    /// over).
    fn hand(&self, sig: c_int) -> bool {
        let Some(&(_, id)) = self.signals.iter().find(|&&(n, _)| n == sig) else {
            return true;
        };
        match (&*self.sock).write_all(&[id]) {
            Ok(()) => true,
            // A full socket: a reader this far behind loses the signal.
            Err(e) => e.kind() == ErrorKind::WouldBlock,
        }
    }
}

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The signal handler. It may run at any point of any thread, so it takes no lock, allocates nothing
/// and keeps `errno`. A full socket drops the signal: the write end is non-blocking.
extern "C" fn on_signal(sig: c_int) {
    let _errno = errno::Keep::new();
    // SAFETY: `getpid`, `sigaction` and `kill` are async-signal-safe.
    let pid = unsafe { libc::getpid() };
    if pid != PID.load(Ordering::SeqCst) {
        // A signal for a child on its way to `exec`, which would give it the default action. Do that
        // now: the signal comes again when this handler returns.
        unsafe {
            libc::sigaction(sig, &action(libc::SIG_DFL), std::ptr::null_mut());
            libc::kill(pid, sig);
        }
        return;
    }
    HANDLING.fetch_add(1, Ordering::SeqCst);
    if let Some(n) = SEEN.get(sig as usize) {
        n.fetch_add(1, Ordering::SeqCst);
    }
    let fd = WAKE.load(Ordering::SeqCst);
    if fd >= 0 {
        let byte = sig as u8;
        // SAFETY: `write` is async-signal-safe; it reads one byte of a live local.
        if unsafe { libc::write(fd, (&raw const byte).cast(), 1) } == 1 {
            CAUGHT.fetch_add(1, Ordering::SeqCst);
        }
    }
    HANDLING.fetch_sub(1, Ordering::SeqCst);
}

/// Set `sig`'s action (or only read it, with `None`) and return the one before.
fn sigaction(sig: c_int, new: Option<&libc::sigaction>) -> libc::sigaction {
    let new = new.map_or(std::ptr::null(), |a| a as *const libc::sigaction);
    // SAFETY: all-zero is a valid `sigaction` (the default action, an empty mask).
    let mut old: libc::sigaction = unsafe { std::mem::zeroed() };
    // SAFETY: both pointers are null or point to a live `sigaction`; `on_signal` is
    // async-signal-safe.
    let rc = unsafe { libc::sigaction(sig, new, &mut old) };
    // The one failure is a signal that has no action to set, and `parse` lets none through.
    assert_eq!(rc, 0, "sigaction({sig}): {}", Error::last_os_error());
    old
}

/// An action that calls `handler` (or `SIG_IGN`/`SIG_DFL`) and restarts the interrupted system call.
fn action(handler: libc::sighandler_t) -> libc::sigaction {
    // SAFETY: as in `sigaction`.
    let mut a: libc::sigaction = unsafe { std::mem::zeroed() };
    a.sa_sigaction = handler;
    a.sa_flags = libc::SA_RESTART | libc::SA_ONSTACK;
    a
}

impl State {
    /// Give `sig` the action that the state asks for.
    fn apply(&mut self, sig: c_int) {
        let original = *self
            .original
            .entry(sig)
            .or_insert_with(|| sigaction(sig, None));
        let handled = self.asked(sig) || (self.calls > 0 && self.left_to_the_child(sig));
        let new = if self.fatal == Some(sig) {
            action(libc::SIG_DFL)
        } else if self.ignored.contains(&sig) {
            action(libc::SIG_IGN)
        } else if handled {
            PID.store(std::process::id() as i32, Ordering::SeqCst);
            action(on_signal as extern "C" fn(c_int) as libc::sighandler_t)
        } else {
            original
        };
        sigaction(sig, Some(&new));
    }

    /// Does a running `process.call` leave `sig` to its child? Not when the program took it over, or
    /// was started with it ignored.
    fn left_to_the_child(&self, sig: c_int) -> bool {
        CALL_SIGNALS.contains(&sig)
            && !self.asked(sig)
            && !self.ignored.contains(&sig)
            && self
                .original
                .get(&sig)
                .is_some_and(|a| a.sa_sigaction == libc::SIG_DFL)
    }

    /// Does a channel wait for `sig`?
    fn asked(&self, sig: c_int) -> bool {
        self.subscribers
            .iter()
            .any(|s| s.signals.iter().any(|&(n, _)| n == sig))
    }

    /// Move `signals` from the subscribers to `leaving`.
    fn unsubscribe(&mut self, signals: &[c_int]) {
        for s in &mut self.subscribers {
            let (gone, kept) = s.signals.iter().partition(|(n, _)| signals.contains(n));
            s.signals = kept;
            self.leaving.push(Subscriber {
                signals: gone,
                sock: Arc::clone(&s.sock),
            });
        }
        self.subscribers.retain(|s| !s.signals.is_empty());
    }
}

/// Take the ones of `signals` that the OS holds for this process: their handlers run here, now. The OS
/// gives such a signal to a thread that may still wait for a CPU, and until it runs, a new action
/// would apply to the signal too. POSIX: unblocking a pending signal delivers it before the return.
fn take_pending(signals: &[c_int]) {
    // SAFETY: the sets are live locals, and this thread's mask is as before at the end.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        let mut before: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for &sig in signals {
            libc::sigaddset(&mut set, sig);
        }
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, &mut before);
        libc::pthread_sigmask(libc::SIG_SETMASK, &before, std::ptr::null_mut());
    }
}

/// End `notify` and `ignore` for `signals`, or ignore them from now on. A signal caught before this
/// still reaches its channels (Go's `signal.Stop`): take the pending ones, change the action, wait
/// for the caught ones to arrive, then close the channels with no signal left.
fn take_away(signals: &[c_int], ignore: bool) {
    let _one = TAKING.lock().unwrap_or_else(|e| e.into_inner());
    take_pending(signals);
    {
        let mut st = state();
        st.unsubscribe(signals);
        for &sig in signals {
            if ignore {
                st.ignored.insert(sig);
            } else {
                st.ignored.remove(&sig);
            }
            // An untouched signal still has its first action.
            if ignore || st.original.contains_key(&sig) {
                st.apply(sig);
            }
        }
    }
    let wait = |done: &dyn Fn() -> bool| {
        while !done() {
            std::thread::sleep(Duration::from_micros(20));
        }
    };
    wait(&|| HANDLING.load(Ordering::SeqCst) == 0);
    let caught = CAUGHT.load(Ordering::SeqCst);
    wait(&|| DELIVERED.load(Ordering::SeqCst) >= caught);
    state().leaving.clear();
}

/// The thread that hands each signal to its subscribers.
fn deliver(mut wake: UnixStream) {
    let mut buf = [0u8; 64];
    loop {
        let n = match wake.read(&mut buf) {
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            // The other end is never closed.
            Err(e) => unreachable!("the signal socket failed: {e}"),
        };
        let mut st = state();
        for &byte in &buf[..n] {
            let sig = c_int::from(byte);
            for s in &st.leaving {
                s.hand(sig);
            }
            let mut gone = Vec::new();
            st.subscribers.retain(|s| {
                let there = s.hand(sig);
                if !there {
                    gone.extend(s.signals.iter().map(|&(n, _)| n));
                }
                there
            });
            for sig in gone {
                st.apply(sig);
            }
        }
        drop(st);
        DELIVERED.fetch_add(n, Ordering::SeqCst);
    }
}

/// Make the socket pair of the handler and start [`deliver`], once per process.
fn start_delivery(_: &MutexGuard<State>) -> Result<()> {
    if WAKE.load(Ordering::SeqCst) >= 0 {
        return Ok(());
    }
    let (rx, tx) = UnixStream::pair()?;
    tx.set_nonblocking(true)?;
    std::thread::Builder::new()
        .name("chezzi-signal".into())
        .spawn(move || deliver(rx))?;
    WAKE.store(tx.into_raw_fd(), Ordering::SeqCst);
    Ok(())
}

/// The numbers of `names`, for a call that catches or ignores them.
fn parse(names: &[String]) -> std::result::Result<Vec<c_int>, String> {
    if names.is_empty() {
        return Err("the list of signals is empty".into());
    }
    names
        .iter()
        .map(|name| match number(name)? {
            libc::SIGKILL | libc::SIGSTOP => Err(format!("{name} cannot be caught or ignored")),
            n => Ok(n),
        })
        .collect()
}

/// The number of the `Signal` variant `name`.
pub(super) fn number(name: &str) -> std::result::Result<c_int, String> {
    SIGNALS
        .iter()
        .find(|(n, _)| *n == name)
        .map(|&(_, sig)| sig)
        .ok_or_else(|| format!("unknown signal {name}"))
}

/// [`open`] of the signals `names`.
fn subscribe(names: &[String]) -> std::result::Result<UnixStream, String> {
    let numbers = parse(names)?;
    let io = |e: Error| e.to_string();
    let (rx, tx) = UnixStream::pair().map_err(io)?;
    rx.set_nonblocking(true).map_err(io)?;
    tx.set_nonblocking(true).map_err(io)?;
    let mut signals: Vec<(c_int, u8)> = Vec::new();
    for (i, &sig) in numbers.iter().enumerate() {
        // A list that names a signal twice asks for it once, so at most `SIGNALS.len()` are kept.
        if !signals.iter().any(|&(n, _)| n == sig) {
            let id = u8::try_from(i).map_err(|_| "the list of signals is too long".to_string())?;
            signals.push((sig, id));
        }
    }
    let mut st = state();
    start_delivery(&st).map_err(io)?;
    st.subscribers.push(Subscriber {
        signals,
        sock: Arc::new(tx),
    });
    for sig in numbers {
        st.ignored.remove(&sig);
        st.apply(sig);
    }
    Ok(rx)
}

/// `open(names)`: a stream that gets one byte per signal, the signal's place in `names`. The other
/// end closes when the last of them is taken away.
fn open(h: &mut dyn Host) -> std::result::Result<NativeRet, HostError> {
    expect_args(h, "open", 1)?;
    let r = subscribe(&h.arg_str_list(0)?);
    Ok(result_of(r, |rx| {
        socket_ret(Backing::Stream(StreamFd::Unix(rx)))
    }))
}

/// `ignore(names)`: ignore the signals, and take them from the channels.
fn ignore(h: &mut dyn Host) -> std::result::Result<NativeRet, HostError> {
    expect_args(h, "ignore", 1)?;
    let r = parse(&h.arg_str_list(0)?).map(|signals| take_away(&signals, true));
    Ok(result_of(r, |()| NativeRet::Nil))
}

/// `reset(names)`: end `notify` and `ignore` for the signals. KILL and STOP never had either.
fn reset(h: &mut dyn Host) -> std::result::Result<NativeRet, HostError> {
    expect_args(h, "reset", 1)?;
    let signals = h
        .arg_str_list(0)?
        .iter()
        .map(|name| number(name))
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|message| HostError { message })?;
    take_away(&signals, false);
    Ok(NativeRet::Nil)
}

/// `send(pid, name)`: one signal to one process. The OS reads a pid of 0 or less as a group.
fn send(h: &mut dyn Host) -> std::result::Result<NativeRet, HostError> {
    expect_args(h, "send", 2)?;
    let pid = h.arg_int(0)?;
    let sig = number(&h.arg_str(1)?).map_err(|message| HostError { message })?;
    let r = if pid <= 0 {
        Err(format!("a pid must be positive, got {pid}"))
    } else {
        // A number no pid can hold names no process.
        i32::try_from(pid)
            .map_err(|_| Error::from_raw_os_error(libc::ESRCH))
            .and_then(|pid| kill(pid, sig))
            .map_err(|e| e.to_string())
    };
    Ok(result_of(r.map_err(|e| format!("send: {e}")), |()| {
        NativeRet::Nil
    }))
}

/// The rule for a child on the program's terminal, as bash has it for a foreground command, from its
/// start to its end. Ctrl-C and Ctrl-\ reach the program and the child: the program goes on, and ends
/// of the signal only when the child did. A signal that the program asked for or ignores changes
/// nothing here. A child that is dropped before its end was seen ends the rule too.
#[derive(Debug)]
pub(super) struct Followed {
    /// [`seen`] of each of [`CALL_SIGNALS`] at the start.
    before: [u32; 2],
}

impl Followed {
    /// The child runs already, so a Ctrl-C before this call ends the program: a handler that was there
    /// first would take a signal that no child ever gets.
    pub(super) fn begin() -> Followed {
        let before = CALL_SIGNALS.map(seen);
        count_call(|n| n + 1);
        Followed { before }
    }

    /// The child ended with `status`. `drain` writes out what the program printed.
    pub(super) fn end(self, status: ExitStatus, drain: impl FnOnce()) {
        for (sig, before) in CALL_SIGNALS.into_iter().zip(self.before) {
            if status.signal() == Some(sig) && state().left_to_the_child(sig) && saw(sig, before) {
                drain();
                end_by(sig);
            }
        }
    }
}

impl Drop for Followed {
    fn drop(&mut self) {
        // A Ctrl-C that the child took may still wait for a CPU here.
        take_pending(&CALL_SIGNALS);
        count_call(|n| n - 1);
    }
}

/// Set the number of running `process.call`s, and the two actions that depend on it.
fn count_call(change: impl FnOnce(usize) -> usize) {
    let mut st = state();
    st.calls = change(st.calls);
    for sig in CALL_SIGNALS {
        st.apply(sig);
    }
}

fn seen(sig: c_int) -> u32 {
    SEEN[sig as usize].load(Ordering::SeqCst)
}

/// Did `sig` arrive here too since the count was `before`? The OS sends it to the program and the
/// child at once, but the handler may run on a thread that has no CPU yet, so give it a moment.
fn saw(sig: c_int, before: u32) -> bool {
    for _ in 0..100 {
        if seen(sig) != before {
            return true;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    false
}

/// End this process by `sig`, so that the parent sees that signal as the cause.
fn end_by(sig: c_int) -> ! {
    let mut st = state();
    st.fatal = Some(sig);
    st.apply(sig);
    // SAFETY: `raise` touches no memory of ours; the default action ends the process.
    unsafe { libc::raise(sig) };
    // Only a thread that blocks the signal gets here.
    std::process::exit(128 + sig)
}

/// Send `sig` to the process `pid`. To this process it goes through this thread, so its handler has
/// run when this returns. A `kill` may go to another thread, and between taking the signal and
/// running the handler that thread is where [`take_pending`] cannot see the signal.
pub(super) fn kill(pid: i32, sig: c_int) -> Result<()> {
    // SAFETY: `kill` and `raise` touch no memory of ours.
    let rc = unsafe {
        if pid == libc::getpid() {
            libc::raise(sig)
        } else {
            libc::kill(pid, sig)
        }
    };
    match rc {
        0 => Ok(()),
        _ => Err(Error::last_os_error()),
    }
}

/// Callable members of `std._signal`. `(name, fn, kind)`.
pub const MEMBERS: &[(&str, NativeFn, Kind)] = &[
    ("open", open, Kind::Inline),
    ("ignore", ignore, Kind::Inline),
    ("reset", reset, Kind::Inline),
    ("send", send, Kind::Inline),
];

#[cfg(test)]
mod tests {
    use super::*;

    /// [`SIGNALS`] is the `Signal` enum of `std/signal/_names.chz`, and `SEEN` has a place for each.
    #[test]
    fn the_table_is_the_std_enum() {
        let i = super::super::std_embed::STD_FILES
            .iter()
            .position(|(rel, _)| *rel == "signal/_names.chz")
            .expect("std/signal/_names.chz");
        let (module, _) = super::super::std_embed::decode_ast(i).expect("std file parses");
        let variants: Vec<String> = module
            .stmts
            .iter()
            .find_map(|s| match &s.kind {
                crate::ast::StmtKind::Enum { variants, .. } => {
                    Some(variants.iter().map(|v| v.name.clone()).collect())
                }
                _ => None,
            })
            .expect("enum Signal");
        let table: Vec<&str> = SIGNALS.iter().map(|(n, _)| *n).collect();
        assert_eq!(variants, table);
        assert!(SIGNALS.iter().all(|&(_, n)| (n as usize) < SEEN.len()));
    }
}
