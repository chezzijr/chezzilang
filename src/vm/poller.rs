//! D6 — the netpoller: one process-wide thread owning a [`polling::Poller`] (epoll / kqueue / IOCP),
//! turning a would-block socket op into a cheap fiber-park instead of a pinned worker.
//!
//! When a non-blocking socket op (`read`/`write`/`accept`) returns `WouldBlock`, the VM rewinds its
//! `ip` (so the op re-executes on resume) and hands the parked [`Fiber`] + its fd to this service via
//! [`register`]. The poll thread `wait()`s on OS readiness; when the fd fires it injects the fiber
//! back onto its nursery scheduler via the **existing** [`MnSched::complete_offload`] (inflight →
//! runnable + `notify`), exactly like the blocking pool / timer completion. The op then **re-runs**
//! — there is no `resume_native` result to stash, unlike an offloaded native (which computes a value
//! off-thread); the socket op simply tries again on a now-ready fd.
//!
//! **Accounting.** A socket-parked fiber is counted in `MnSched::inflight` (it WILL be woken by the
//! OS), *not* in the `parked` buckets (which are deadlock-eligible). [`super::MnSched::poll_park_offload`]
//! does the running→inflight transition before calling [`register`]; [`MnSched::complete_offload`]
//! does inflight→runnable on the inject — so the deadlock predicate is unchanged (an in-flight socket
//! op vetoes a false deadlock; a lone `accept`-parked server with no client correctly never
//! self-terminates, Go-identical).
//!
//! **fd lifecycle.** Any number of fibers may wait on one fd, for reads and for writes, as in Go. The
//! fd has one oneshot registration, armed for every direction that a waiter wants. Each exit path
//! goes through [`take_waiters`], which arms the fd again for the waiters that stay, or `delete`s it
//! when none does: `polling::Poller::add` requires the `delete` before the fd is dropped, and the fd
//! is open until then (the fibers are not injected yet). [`deregister`] (called by a socket `close`
//! that races a pending park) re-injects every stranded fiber so it resumes, finds the socket closed,
//! and faults cleanly — never lost, never an `inflight` leak.
//!
//! **Cancel/fault draining (D6b).** A poller-parked fiber lives in this service's registry, *not* in
//! the scheduler's `parked` buckets — so B3.4's parked-set drain (which walks `parked`) does not
//! reach it. [`drain_where`] closes that gap: every cancel (a sibling fault, `os.exit`, `cancel`)
//! goes through `mnsched_verdict::cancel`, whose drain runs it beside the parked half and re-injects every
//! fiber of the cancelled family parked on its sockets (TICKET-200). The
//! re-injected fiber resumes and hits the cancel check at [`super::Vm::run_until`]'s loop-top BEFORE
//! its rewound socket op re-runs, so it unwinds as `cancelled` and the fault propagates — the
//! `parallel` joins instead of wedging. A net server may now share a nursery with a fallible sibling.
//! (Deadlock detection still needs no drain: an `inflight` poller-parked fiber vetoes a false
//! deadlock, so the predicate can't fire while one is parked — only the cancel/fault path could
//! strand them, and that is now drained.)

use super::{Fiber, MnSched, ScopeCancel};
use crate::native::fd::Interest;
use polling::{Event, Events, Poller};
use std::cmp::Reverse;
use std::collections::{BTreeSet, BinaryHeap, HashMap};
use std::os::fd::{BorrowedFd, RawFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// One parked socket op: the fiber (moved in, injected back on readiness), which nursery scheduler to
/// inject it into, and what it waits for.
struct Parked {
    fiber: Fiber,
    sched: Arc<MnSched>,
    interest: Interest,
    /// D6c — the op's optional read/accept/write timeout deadline. `Some(d)` iff the socket op was
    /// given a `timeout_ms`: if no event woke it by `d`, [`fire_due_socket_timeouts`] removes
    /// it from its entry and re-injects the fiber with its `poll_timed_out` marker set so the
    /// rewound op returns `Err("timeout")`. `None` = park forever (the existing read/accept/connect
    /// behavior). Readiness wins ties: the events loop removes the waiter it wakes before the timeout
    /// sweep, both under the same registry lock.
    deadline: Option<Instant>,
    /// Tells apart the rows of [`Registry::deadlines`] that end at one instant.
    seq: u64,
}

/// An fd with parked ops, and the ops of each direction in park order. Never empty in the registry.
struct Entry {
    fd: RawFd,
    /// Apart from the writers, so [`Entry::event`] needs no scan: each park asks for it.
    readers: Vec<Parked>,
    writers: Vec<Parked>,
}

/// The parked ops by poll key.
#[derive(Default)]
struct Registry {
    fds: HashMap<usize, Entry>,
    /// `(deadline, seq, poll key)` of each parked op with a deadline, and of no other, so the poll
    /// thread finds the next one and the due ones without a scan. [`Registry::file_deadline`] adds a
    /// row, [`take_waiters`] removes it.
    deadlines: BTreeSet<(Instant, u64, usize)>,
    next_seq: u64,
}

impl Registry {
    /// File the deadline of a waiter of `key`. Is it the earliest one now?
    fn file_deadline(&mut self, deadline: Instant, seq: u64, key: usize) -> bool {
        let row = (deadline, seq, key);
        self.deadlines.insert(row);
        self.deadlines.first() == Some(&row)
    }

    /// The poll keys with a waiter whose deadline is `now` or earlier.
    fn due(&self, now: Instant) -> Vec<usize> {
        let due = self.deadlines.iter().take_while(|(d, ..)| *d <= now);
        let mut keys: Vec<usize> = due.map(|&(.., key)| key).collect();
        keys.sort_unstable();
        keys.dedup();
        keys
    }
}

impl Entry {
    /// The oneshot event that covers every waiter.
    fn event(&self, key: usize) -> Event {
        Event::new(key, !self.readers.is_empty(), !self.writers.is_empty())
    }

    fn waiters(&self) -> impl Iterator<Item = &Parked> {
        self.readers.iter().chain(&self.writers)
    }

    fn push(&mut self, p: Parked) {
        match p.interest {
            Interest::Read => self.readers.push(p),
            Interest::Write => self.writers.push(p),
        }
    }

    /// The fd, which is open while the entry is in the registry: each waiter roots its owner, and a
    /// `close` calls [`deregister`] before it drops the fd.
    fn borrow_fd(&self) -> BorrowedFd<'_> {
        // SAFETY: open, as above.
        unsafe { BorrowedFd::borrow_raw(self.fd) }
    }
}

/// Remove the waiters of `key` that `pick` selects, in park order per direction, for the caller to inject with the
/// registry lock released. The fd is armed for those that stay: an fd that is still ready fires at
/// once, so a wake that a cancelled fiber did not use reaches the next one.
fn take_waiters(
    poller: &Poller,
    reg: &mut Registry,
    key: usize,
    mut pick: impl FnMut(&Parked) -> bool,
) -> Vec<Parked> {
    let Some(entry) = reg.fds.get_mut(&key) else {
        return Vec::new();
    };
    let mut taken: Vec<Parked> = entry.readers.extract_if(.., |p| pick(p)).collect();
    taken.extend(entry.writers.extract_if(.., |p| pick(p)));
    for p in &taken {
        if let Some(d) = p.deadline {
            reg.deadlines.remove(&(d, p.seq, key));
        }
    }
    if entry.waiters().next().is_none() {
        let _ = poller.delete(entry.borrow_fd());
        reg.fds.remove(&key);
    } else {
        poller
            .modify(entry.borrow_fd(), entry.event(key))
            .expect("netpoller modify");
    }
    taken
}

/// [`take_waiters`] over the whole registry. An fd with no selected waiter stays as it is.
fn sweep_waiters(
    poller: &Poller,
    reg: &mut Registry,
    pick: impl Fn(&Parked) -> bool,
) -> Vec<Parked> {
    let keys: Vec<usize> = reg
        .fds
        .iter()
        .filter(|(_, e)| e.waiters().any(&pick))
        .map(|(k, _)| *k)
        .collect();
    keys.into_iter()
        .flat_map(|k| take_waiters(poller, reg, k, &pick))
        .collect()
}

/// A scheduled timer job (D6b — folded in from the former dedicated timer thread). Owns the parked
/// fiber + scheduler `Arc` by move, exactly like a [`Parked`]; the poll thread runs it when due.
pub type TimerJob = Box<dyn FnOnce() + Send + 'static>;

/// A timer that a party other than its job can stop (Go's `Timer.Stop`): a sleep a cancel ended.
/// Both flags are written under the timers lock only.
#[derive(Default)]
pub struct TimerStop {
    /// Stopped: its job never runs.
    stopped: AtomicBool,
    /// Its entry is in the heap.
    queued: AtomicBool,
}

impl TimerStop {
    fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Relaxed)
    }
}

/// One scheduled `sleep_ms` timer. Ordered by `(deadline, seq)` only — the `seq` tie-breaker keeps the
/// order total without requiring `TimerJob: Ord` (the job is never compared).
struct TimerEntry {
    deadline: Instant,
    seq: u64,
    job: TimerJob,
    /// Set for a timer that can be stopped ([`stop_timer`]).
    stop: Option<Arc<TimerStop>>,
}
impl PartialEq for TimerEntry {
    fn eq(&self, other: &Self) -> bool {
        self.deadline == other.deadline && self.seq == other.seq
    }
}
impl Eq for TimerEntry {}
impl PartialOrd for TimerEntry {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for TimerEntry {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.deadline
            .cmp(&other.deadline)
            .then(self.seq.cmp(&other.seq))
    }
}

/// The pending-timer min-heap (stored as `Reverse<TimerEntry>` so the max-heap yields the *earliest*
/// deadline on `peek`/`pop`) plus a monotonic tie-breaker counter.
#[derive(Default)]
struct Timers {
    heap: BinaryHeap<Reverse<TimerEntry>>,
    next_seq: u64,
    /// Stopped entries still in the heap. Go's rule (`runtime/time.go`): once they pass a quarter
    /// of the heap, [`Timers::stop`] removes them all, so the heap stays within 4/3 of its live
    /// timers and the removal costs O(1) per stop, amortized.
    zombies: usize,
}

impl Timers {
    fn push(&mut self, deadline: Instant, job: TimerJob, stop: Option<Arc<TimerStop>>) {
        if let Some(s) = &stop {
            if s.is_stopped() {
                return;
            }
            s.queued.store(true, Ordering::Relaxed);
        }
        let seq = self.next_seq;
        self.next_seq += 1;
        self.heap.push(Reverse(TimerEntry {
            deadline,
            seq,
            job,
            stop,
        }));
    }

    /// The next job due by `now`; a stopped entry is dropped on the way.
    fn pop_due(&mut self, now: Instant) -> Option<TimerJob> {
        while self.heap.peek().is_some_and(|Reverse(e)| e.deadline <= now) {
            let Reverse(e) = self.heap.pop()?;
            if let Some(s) = &e.stop {
                s.queued.store(false, Ordering::Relaxed);
                if s.is_stopped() {
                    self.zombies -= 1;
                    continue;
                }
            }
            return Some(e.job);
        }
        None
    }

    /// Stop `s`. Returns the entries it removed, for the caller to drop with no lock held: a job
    /// can own the last handle of a sched.
    fn stop(&mut self, s: &TimerStop) -> Vec<TimerEntry> {
        if s.stopped.swap(true, Ordering::Relaxed) || !s.queued.load(Ordering::Relaxed) {
            return Vec::new();
        }
        self.zombies += 1;
        if self.zombies <= self.heap.len() / 4 {
            return Vec::new();
        }
        self.zombies = 0;
        let (dead, live): (Vec<_>, Vec<_>) = std::mem::take(&mut self.heap)
            .into_vec()
            .into_iter()
            .partition(|Reverse(e)| e.stop.as_ref().is_some_and(|s| s.is_stopped()));
        self.heap = live.into();
        dead.into_iter().map(|Reverse(e)| e).collect()
    }
}

/// The poller + its registry + the timer heap, shared (by `Arc`) between the registering worker threads
/// and the single poll thread. `poller` is `Sync` — the crate explicitly allows `add`/`delete`/`notify`
/// from other threads while one thread is blocked in `wait` — so it sits beside the `Mutex`'d registry
/// and timer heap, not inside them.
struct Inner {
    poller: Poller,
    registry: Mutex<Registry>,
    /// D6b — the `sleep_ms` deadlines, folded onto this one thread: the poll loop waits with a
    /// deadline-bounded timeout and fires due jobs on wake, so sleeps + socket readiness share a
    /// single OS thread (no separate timer thread). A `submit_timer` `notify()`s the poll thread to
    /// re-evaluate its timeout in case the new deadline is sooner than the one it is sleeping until.
    timers: Mutex<Timers>,
}

/// The process-wide netpoller handle (the `Arc<Inner>` is also held by the poll thread).
pub struct NetPoller {
    inner: Arc<Inner>,
}

static SERVICE: OnceLock<NetPoller> = OnceLock::new();

/// Register read/write interest on `fd` under `key`, parking `fiber` (to be injected back into
/// `sched`) until the OS reports readiness. Called by [`super::MnSched::poll_park_offload`] *after* it
/// has done running→inflight, so the fiber is accounted as in-flight before the OS can wake it.
/// Returns `Some(fiber)` WITHOUT registering iff `cancel` — the PARKING FIBER'S SCOPE cancel, handed
/// in by `poll_park_offload` (NOT the sched's legacy global/outermost `MnSched::cancel`, which a
/// cancelled INNER scope does not set) — is already tripped on the scope's own flag or any
/// ancestor's (DEC-118, TICKET-200: a sibling faulted, or an `Executor`'s `cancel` fired, while
/// this fiber was on its way to park), OR iff `closed` (W15-1: the owning `FdCore` was `close()`d while
/// this op was on its way to park) is already set. The caller must re-inject it so it resumes and
/// unwinds or re-faults on the closed handle, rather than parking on a poller that [`drain_where`] may
/// have already swept or arming an fd `close` is about to drop. `None` on a normal park. The cancel +
/// closed reads + the insert happen under the registry lock that `drain_where` also holds, so park and
/// drain/close are serialized: the fiber is either registered-then-drained or rejected.
#[allow(clippy::too_many_arguments)] // the park identity + the scope cancel + the W15-1 closed flag + the D6c deadline
#[must_use]
pub fn register(
    key: usize,
    fd: RawFd,
    interest: Interest,
    fiber: Fiber,
    sched: Arc<MnSched>,
    cancel: ScopeCancel,
    closed: Arc<AtomicBool>,
    deadline: Option<Instant>,
) -> Option<Fiber> {
    SERVICE
        .get_or_init(NetPoller::new)
        .register(key, fd, interest, fiber, sched, cancel, closed, deadline)
}

/// De-register the pending parks on `key` (a socket `close` racing them). If fibers were still
/// parked, delete the fd interest and re-inject them (the re-run hits the now-closed socket → clean
/// fault) — returns `true`. `false` if nothing was registered (the common `close`-after-use case,
/// where no fiber is parked).
pub fn deregister(key: usize) -> bool {
    SERVICE.get_or_init(NetPoller::new).deregister(key)
}

/// D6b — the netpoller half of the cancel drain: re-inject every fiber of `sched` parked on a socket
/// that `wakes` selects (for a scope family, [`Fiber::woken_by`]). A
/// re-injected fiber resumes, hits the cancel check at [`super::Vm::run_until`]'s loop-top (BEFORE
/// its rewound socket op re-runs), and unwinds as `cancelled` — so the fault propagates and the
/// nursery joins instead of hanging on a poller-parked peer. A no-op if the family has nothing
/// parked on the poller (the common case).
///
/// Family-scoped, not sched-wide (§2c1): a nested eager nursery is a SCOPE on the enclosing scope's
/// sched, so a sched-wide sweep would yank the OUTER scope's socket-parked fibers off the poller too.
/// Called only by [`super::MnSched::drain_where`], which drains the `parked` half beside it
/// (TICKET-200: a socket-parked fiber is counted `inflight`, not `parked`, so a drain of one half
/// strands it). TICKET-289 — `wakes` is any matcher: a family's ([`Fiber::woken_by`]) or the
/// fibers under an Executor job's flag (`Task.cancel()`).
pub fn drain_where(sched: &MnSched, wakes: &dyn Fn(&Fiber) -> bool) {
    SERVICE
        .get_or_init(NetPoller::new)
        .drain_where(sched, wakes);
}

/// D6b — schedule `job` to run on (or just after) `deadline`, on the netpoller's single poll thread
/// (lazily created on first use). Folds the former dedicated timer thread onto the poll thread: a
/// `std.time.sleep_ms` re-enqueues its parked fiber here exactly as a socket readiness event does.
/// Callable from any thread (the worker draining `MnSched::offload`); a socket-free `--parallel`
/// program that only sleeps still spins this one thread.
pub fn submit_timer(deadline: Instant, job: TimerJob) {
    SERVICE
        .get_or_init(NetPoller::new)
        .submit_timer(deadline, job, None);
}

/// [`submit_timer`] for a timer [`stop_timer`] can stop.
pub fn submit_stoppable_timer(deadline: Instant, job: TimerJob, stop: Arc<TimerStop>) {
    SERVICE
        .get_or_init(NetPoller::new)
        .submit_timer(deadline, job, Some(stop));
}

/// Stop a timer [`submit_stoppable_timer`] armed: its job never runs, and its entry leaves the heap
/// (see [`Timers::zombies`]). A no-op once its job ran.
pub fn stop_timer(stop: &TimerStop) {
    let removed = SERVICE.get_or_init(NetPoller::new).lock_timers().stop(stop);
    drop(removed);
}

impl NetPoller {
    fn new() -> Self {
        let inner = Arc::new(Inner {
            poller: Poller::new().expect("failed to create the netpoller"),
            registry: Mutex::default(),
            timers: Mutex::new(Timers::default()),
        });
        let t = Arc::clone(&inner);
        // The poll thread only locks the registry + calls `complete_offload` (which re-enqueues a
        // fiber on its scheduler); it never runs VM bytecode, so the default stack is ample.
        let birth = super::birth::Birth::begin();
        std::thread::Builder::new()
            .name("chezzi-netpoller".into())
            .spawn(move || {
                drop(birth);
                poll_loop(&t)
            })
            .expect("failed to spawn the chezzi netpoller thread");
        NetPoller { inner }
    }

    #[allow(clippy::too_many_arguments)] // the park identity (key/fd/interest/fiber/sched/cancel) + W15-1 closed + D6c deadline
    fn register(
        &self,
        key: usize,
        fd: RawFd,
        interest: Interest,
        fiber: Fiber,
        sched: Arc<MnSched>,
        cancel: ScopeCancel,
        closed: Arc<AtomicBool>,
        deadline: Option<Instant>,
    ) -> Option<Fiber> {
        // The whole op runs under the registry lock so that registration is atomic w.r.t. `drain_where`
        // / the fire path / `deregister` (all reg-locked): the cancel check + the insert + the fd `add`
        // never interleave with a sweep that would observe a half-armed entry or delete an fd this is
        // about to arm. Filing the entry before arming also keeps the poll thread from ever seeing an
        // armed fd with no registry row.
        let mut reg = self.lock_registry();
        // Park-vs-cancel gap (mirrors `MnSched::park`): a sibling may have tripped cancel after this
        // fiber passed the `run_until` loop-top cancel check but before it reached here. `cancel` is the
        // PARKING FIBER'S SCOPE cancel (handed in by `poll_park_offload`) — reading `sched.cancel` here
        // would only see the OUTERMOST nursery's flag and let a fiber of a cancelled INNER scope park on
        // an already-swept poller. Read it under the SAME lock `drain_where` sweeps under, so the two are
        // serialized — hand the fiber back to unwind rather than park it on a poller a past sweep drained.
        // TICKET-188: a tripped flag of a nursery this fiber OWNS (a child faulted) hands it back too.
        // TICKET-200: so does an ANCESTOR's flag (`ScopeCancel::tripped`, an `Executor`'s
        // `cancel`), or a cancel whose drain already passed this registry misses this park.
        if fiber.cancel_wakes(cancel.tripped()) || closed.load(Ordering::Acquire) {
            return Some(fiber);
        }
        let seq = reg.next_seq;
        reg.next_seq += 1;
        let first = !reg.fds.contains_key(&key);
        let entry = reg.fds.entry(key).or_insert_with(|| Entry {
            fd,
            readers: Vec::new(),
            writers: Vec::new(),
        });
        entry.push(Parked {
            fiber,
            sched,
            interest,
            deadline,
            seq,
        });
        let ev = entry.event(key);
        // SAFETY: `fd` is owned by the live `FdCore` rooted on the parked fiber's operand stack.
        // `close()` (W15-1) stores `closed` and `deregister`s BEFORE it drops the stream, and the
        // `closed` check above (under this same lock) refuses any park that arrives after `closed`
        // is set — so a `close` racing this `register` either loses (this park runs, then `close`'s
        // `deregister` deletes it before the drop) or wins (this park is refused before it ever
        // arms the fd). Either way `add` never arms a closed or reused fd, satisfying `add`'s
        // delete-before-drop contract.
        if first {
            if let Err(e) = unsafe { self.inner.poller.add(fd, ev) } {
                // An fd that C gave can be one that `epoll` refuses: the netpoller's own, say. The
                // call runs again and gives the error.
                let Entry {
                    mut readers,
                    mut writers,
                    ..
                } = reg.fds.remove(&key).expect("filed above");
                let Parked { fiber, .. } = readers.pop().or(writers.pop()).expect("one waiter");
                let errno = e.raw_os_error().unwrap_or(libc::EINVAL);
                fiber.ctx.poll_refused.store(errno, Ordering::Relaxed);
                return Some(fiber);
            }
        } else {
            self.inner
                .poller
                .modify(entry.borrow_fd(), ev)
                .expect("netpoller modify");
        }
        // D6c — the poll thread sleeps until the earliest deadline, so wake it only for an earlier
        // one: a wake per park makes N parks cost N wakes. `notify` reaches the current or following
        // `wait`, so there is no lost-wakeup window between `next_timeout`'s read and the `wait`.
        let earliest = deadline.is_some_and(|d| reg.file_deadline(d, seq, key));
        drop(reg);
        if earliest {
            let _ = self.inner.poller.notify();
        }
        None
    }

    fn deregister(&self, key: usize) -> bool {
        // Remove + disarm the fd UNDER the registry lock (serialized with `register`'s arm), then
        // re-inject with the lock released (`complete_offload` takes the sched lock).
        let woken = take_waiters(&self.inner.poller, &mut self.lock_registry(), key, |_| true);
        let found = !woken.is_empty();
        for Parked { fiber, sched, .. } in woken {
            sched.complete_offload(fiber); // inflight→runnable; the re-run faults on the closed socket
        }
        found
    }

    /// TICKET-200 — the match of [`Self::drain_where`]: parked on `sched` (same scheduler instance)
    /// and selected by `wakes`.
    fn wakes(p: &Parked, sched: &MnSched, wakes: &dyn Fn(&Fiber) -> bool) -> bool {
        std::ptr::eq(Arc::as_ptr(&p.sched), sched) && wakes(&p.fiber)
    }

    fn drain_where(&self, sched: &MnSched, wakes: &dyn Fn(&Fiber) -> bool) {
        // Collect-and-remove the matching waiters UNDER the registry lock, then release it before
        // touching the scheduler: `complete_offload` takes the sched lock, so doing it here (registry
        // lock held) would nest registry→sched, whereas the fire path nests sched alone — keep the
        // registry lock leaf-level to rule out any lock-order inversion. Selection is by pointer
        // identity (same scheduler instance), not the deadlock-error/cancel token — plus the fiber's
        // family, because §2c1 makes NESTED nurseries share one sched and sched-identity alone stopped
        // being scope-selective. Sibling nurseries are never disturbed.
        let drained = sweep_waiters(&self.inner.poller, &mut self.lock_registry(), |p| {
            Self::wakes(p, sched, wakes)
        });
        for Parked { fiber, sched, .. } in drained {
            sched.complete_offload(fiber); // inflight→runnable; the re-run unwinds on the cancel flag
        }
    }

    fn submit_timer(&self, deadline: Instant, job: TimerJob, stop: Option<Arc<TimerStop>>) {
        self.lock_timers().push(deadline, job, stop);
        // Wake the poll thread so it re-evaluates the nearest deadline: this new entry may be sooner
        // than the timeout it is currently sleeping until (and `notify` wakes the *current or
        // following* `wait`, so there is no lost-wakeup window between timeout-compute and `wait`).
        let _ = self.inner.poller.notify();
    }

    fn lock_registry(&self) -> std::sync::MutexGuard<'_, Registry> {
        self.inner
            .registry
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    fn lock_timers(&self) -> std::sync::MutexGuard<'_, Timers> {
        self.inner.timers.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The poll thread's lifetime: wait until a fd is ready OR the nearest timer deadline elapses (or a
/// `notify` from a new socket/timer registration), then fire every due timer and inject each ready
/// fd's parked fiber back onto its scheduler. A process daemon — it ends only when the process exits
/// (like the blocking-pool thread); no explicit shutdown. D6b folds the former dedicated timer thread
/// in here: one thread serves both socket readiness and `sleep_ms` deadlines.
fn poll_loop(inner: &Inner) {
    let mut events = Events::new();
    loop {
        events.clear();
        // Bound the wait by the nearest timer deadline (`None` ⇒ no timers ⇒ block until a fd is ready
        // or a `notify`). A past-due deadline yields `Duration::ZERO` so `wait` returns at once to fire
        // it. A failed `wait` (already retried past EINTR internally) just loops.
        let timeout = next_timeout(inner);
        if inner.poller.wait(&mut events, timeout).is_err() {
            continue;
        }
        // Fire due timers first (a timeout-only wake has empty `events`); each re-enqueues its fiber
        // via `complete_offload`, exactly like a fd inject below.
        fire_due_timers(inner);
        wake_ready(inner, &events);
        // D6c — AFTER the ready-fd injects: any socket whose `timeout_ms` deadline elapsed without an
        // event for it. Readiness wins ties — a woken waiter was already removed above (same registry
        // lock), so a fiber injected on data is never double-injected here.
        fire_due_socket_timeouts(inner);
    }
}

/// D6c — re-inject every socket-parked fiber whose `timeout_ms` deadline has passed AND which no
/// event woke (still in the registry), with its `poll_timed_out` marker set so the rewound op returns
/// `Err("timeout")` instead of retrying the syscall. Collect-and-remove UNDER the registry lock (the
/// same lock the events loop removes a woken waiter under, so readiness/timeout races resolve to
/// whichever removed it first — readiness wins because the events loop runs before this), THEN re-inject
/// with the lock released (`complete_offload` takes the sched lock — keep the registry lock leaf-level,
/// matching `drain_where`). The marker is set on the detached fiber's `ctx` (swapped into the live `Vm`
/// on its next schedule-in) — the poll thread never runs VM bytecode, only mutates this flag.
fn fire_due_socket_timeouts(inner: &Inner) {
    let now = Instant::now();
    let timed_out = {
        let mut reg = inner.registry.lock().unwrap_or_else(|e| e.into_inner());
        let due = |p: &Parked| p.deadline.is_some_and(|d| d <= now);
        reg.due(now)
            .into_iter()
            .flat_map(|key| take_waiters(&inner.poller, &mut reg, key, due))
            .collect::<Vec<_>>()
    };
    for Parked { fiber, sched, .. } in timed_out {
        // The rewound op resumes, sees this, returns Err("timeout"). A store through `&`: this
        // thread is not attached to the GC, so it never takes `&mut` of a registered context.
        fiber.ctx.poll_timed_out.store(true, Ordering::Relaxed);
        sched.complete_offload(fiber); // inflight→runnable
    }
}

/// Inject the fibers that `events` wakes back onto their schedulers.
fn wake_ready(inner: &Inner, events: &Events) {
    for ev in events.iter() {
        // One waiter per ready direction, as one datagram or connection serves one op. A hang-up
        // or an error has no direction and every op sees it, so it wakes all.
        let all = ev.is_interrupt() || ev.is_err() == Some(true);
        let (mut read, mut write) = (ev.readable, ev.writable);
        let woken = {
            let mut reg = inner.registry.lock().unwrap_or_else(|e| e.into_inner());
            take_waiters(&inner.poller, &mut reg, ev.key, |p| {
                let ready = match p.interest {
                    Interest::Read => &mut read,
                    Interest::Write => &mut write,
                };
                all || std::mem::take(ready)
            })
        };
        for Parked { fiber, sched, .. } in woken {
            // Inject EXACTLY like a blocking-pool / timer completion: inflight→runnable + wakep.
            // No `resume_native` stash — the socket op re-runs (its `ip` was rewound on park).
            sched.complete_offload(fiber);
        }
    }
}

/// The `wait` timeout: how long until the nearest deadline across BOTH the timer heap (`sleep_ms`,
/// D6b) AND the socket-timeout registry (D6c), `None` if neither has a pending deadline.
/// `saturating_duration_since` yields `Duration::ZERO` for an already-past deadline, so `wait` returns
/// immediately and `fire_due_timers` / `fire_due_socket_timeouts` run it. A parked fd with no timeout never
/// bounds the wait, so a timeout-free server still blocks until readiness.
fn next_timeout(inner: &Inner) -> Option<Duration> {
    let now = Instant::now();
    let timer_dl = {
        let t = inner.timers.lock().unwrap_or_else(|e| e.into_inner());
        t.heap.peek().map(|Reverse(e)| e.deadline)
    };
    let sock_dl = {
        let reg = inner.registry.lock().unwrap_or_else(|e| e.into_inner());
        reg.deadlines.first().map(|&(d, ..)| d)
    };
    // Earliest of the two pending deadlines (either may be `None`).
    let nearest = match (timer_dl, sock_dl) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    nearest.map(|d| d.saturating_duration_since(now))
}

/// Run every timer whose deadline has passed. Each job is popped UNDER the timers lock, then run with
/// the lock RELEASED — a job re-enters the scheduler (`complete_offload` takes the sched lock) and a
/// concurrent `submit_timer` must not block behind it. A panicking job is caught + swallowed (mirrors
/// the blocking pool's job boundary) so it neither poisons the timers lock nor kills the poll thread
/// (which would strand every other sleeper *and* socket).
fn fire_due_timers(inner: &Inner) {
    let now = Instant::now();
    loop {
        let job = inner
            .timers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_due(now);
        match job {
            Some(job) => {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
            }
            None => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::Span;
    use std::io::Write;
    use std::net::{TcpListener, TcpStream};
    use std::os::fd::AsRawFd;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    fn dl_err() -> super::super::RuntimeError {
        super::super::RuntimeError {
            message: "deadlock".into(),
            span: Span::RUNTIME,
            is_assert: false,
            is_over_memory: false,
            is_timed_out: false,
            is_panic: false,
            is_skip: false,
            met_skip: None,
        }
    }

    fn mk_sched() -> Arc<MnSched> {
        Arc::new(MnSched::new(
            1,
            1,
            Arc::new(AtomicBool::new(false)),
            dl_err(),
            0,
        ))
    }

    /// A never-tripped scope cancel (the flag `poll_park_offload` hands `register`).
    fn no_cancel() -> ScopeCancel {
        ScopeCancel {
            own: Arc::new(AtomicBool::new(false)),
            ancestors: Vec::new(),
        }
    }

    fn mk_fiber() -> Fiber {
        Fiber {
            ctx: super::super::CtxBox::default(),
            state: super::super::FiberState::Ready,
            task_index: 0,
            scope_id: 0,
            span: Span::RUNTIME,
            resume_native: None,
            pending: None,
            fault_park: None,
            park_site: None,
            park_deadline: None,
            timer_wait: None,
            cut: None,
            cancel_unwind_faulted: false,
        }
    }

    /// A connected loopback pair; returns (client, accepted-server-stream set non-blocking).
    fn loopback_pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = TcpStream::connect(addr).unwrap();
        let (server, _) = listener.accept().unwrap();
        server.set_nonblocking(true).unwrap();
        (client, server)
    }

    fn wait_until<F: Fn() -> bool>(f: F, what: &str) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !f() {
            assert!(Instant::now() < deadline, "{what} did not happen within 5s");
            std::thread::yield_now();
        }
    }

    /// Only an earlier deadline than every other says "wake the poll thread": a wake per park makes N
    /// parks cost N wakes.
    #[test]
    fn only_the_earliest_deadline_asks_for_a_wake() {
        let mut reg = Registry::default();
        let now = Instant::now();
        let at = |s| now + Duration::from_secs(s);
        assert!(reg.file_deadline(at(5), 0, 1), "the first one");
        assert!(!reg.file_deadline(at(5), 1, 2), "the same instant");
        assert!(!reg.file_deadline(at(9), 2, 3), "a later one");
        assert!(reg.file_deadline(at(1), 3, 2), "an earlier one");
        assert_eq!(reg.due(now), Vec::<usize>::new());
        assert_eq!(reg.due(at(5)), [1, 2], "each key once");
    }

    /// Each way out of the registry takes the waiter's deadline along: a row that stays would be due
    /// for ever, and the poll thread would spin on it. Two waiters per fd: a timeout takes the row of
    /// the earlier one, every other way takes both.
    #[test]
    fn every_way_out_of_the_registry_takes_the_deadline() {
        let rows = |key: usize| {
            let service = SERVICE.get().expect("a park started it");
            let reg = service.lock_registry();
            reg.deadlines.iter().filter(|(.., k)| *k == key).count()
        };
        let far = Instant::now() + Duration::from_secs(3600);
        for (i, way) in ["event", "close", "drain", "timeout"]
            .into_iter()
            .enumerate()
        {
            let key = usize::MAX - 100 - i;
            let (mut client, server) = loopback_pair();
            let sched = mk_sched();
            let first = match way {
                "timeout" => Instant::now() + Duration::from_millis(20),
                _ => far,
            };
            for deadline in [first, far] {
                sched.inflight.fetch_add(1, Ordering::Relaxed);
                let back = register(
                    key,
                    server.as_raw_fd(),
                    Interest::Read,
                    mk_fiber(),
                    Arc::clone(&sched),
                    no_cancel(),
                    Arc::default(),
                    Some(deadline),
                );
                assert!(back.is_none(), "{way}: parked");
            }
            let left = match way {
                "event" => {
                    client.write_all(b"x").unwrap();
                    0 // nobody reads it, so the second waiter wakes too
                }
                "close" => {
                    deregister(key);
                    0
                }
                "drain" => {
                    drain_where(&sched, &|_| true);
                    0
                }
                _ => 1,
            };
            wait_until(|| rows(key) == left, way);
            deregister(key);
            assert_eq!(rows(key), 0, "{way}");
        }
    }

    /// register → OS readiness → the parked fiber is injected back (inflight→runnable, lands on the
    /// global run queue). The core D6 contract.
    #[test]
    fn register_then_event_injects_fiber() {
        let (mut client, server) = loopback_pair();
        let sched = mk_sched();
        sched.inflight.fetch_add(1, Ordering::Relaxed); // simulate poll_park_offload's running→inflight
        assert!(
            register(
                usize::MAX - 1,
                server.as_raw_fd(),
                Interest::Read,
                mk_fiber(),
                Arc::clone(&sched),
                no_cancel(),
                Arc::default(),
                None
            )
            .is_none(),
            "a non-cancel park registers (returns None)"
        );

        // Nothing written yet → fd not readable → fiber stays parked.
        assert_eq!(
            sched.inflight.load(Ordering::Relaxed),
            1,
            "fiber parked before any data"
        );

        client.write_all(b"x").unwrap(); // make the server fd readable
        // Wait on the lock-synchronized global queue, not the bare `inflight` atomic: `complete_offload`
        // drops `inflight` and bumps `runnable` under the core lock, so observing the fiber on `global`
        // (taken under that lock) guarantees both counters have settled.
        wait_until(|| sched.lock().global.len() == 1, "inject");
        assert_eq!(
            sched.inflight.load(Ordering::Relaxed),
            0,
            "inflight→runnable on inject"
        );
        assert_eq!(
            sched.runnable.load(Ordering::Relaxed),
            1,
            "injected fiber is runnable"
        );
        drop(server);
    }

    /// N4 (liveness) — the netpoller park is gated on the PARKING FIBER'S SCOPE cancel, not the
    /// outermost nursery's. A fiber whose INNER scope was cancelled (a sibling faulted, so the cancel's
    /// drain already swept) must be handed back so it resumes and unwinds its `defer`s; if it
    /// were parked on the already-swept poller instead it would be stranded and its scope would never
    /// reach `done == total`. `register` used to read the sched-level (outermost) flag, which is
    /// `false` here, so the park went through.
    #[test]
    fn poll_park_rejects_cancelled_inner_scope() {
        let (_client, server) = loopback_pair();
        let sched = mk_sched(); // scope 0 = the outermost nursery — its cancel stays FALSE
        let inner_cancel = Arc::new(AtomicBool::new(false));
        let inner = sched.register_scope(1, Arc::clone(&inner_cancel), Vec::new());
        inner_cancel.store(true, Ordering::Relaxed); // a sibling of the INNER scope faulted
        let mut fiber = mk_fiber();
        fiber.scope_id = inner;
        fiber.task_index = 1;
        sched.lock().running += 1; // `poll_park_offload` does running → inflight
        sched.poll_park_offload(
            fiber,
            super::super::PollPark {
                key: usize::MAX - 7,
                fd: server.as_raw_fd(),
                interest: Interest::Read,
                closed: Arc::default(),
                deadline: None,
            },
        );
        assert_eq!(
            sched.lock().global.len(),
            1,
            "a cancelled inner scope's fiber is re-injected to unwind, not parked on the netpoller"
        );
        assert_eq!(
            sched.inflight.load(Ordering::Relaxed),
            0,
            "the rejected park went inflight → runnable, not inflight → parked"
        );
        drop(server);
    }

    /// D6c — a deadline-bounded park whose fd NEVER becomes ready: the poll thread fires the timeout,
    /// re-injects the fiber with `poll_timed_out == true`, and disarms the fd (a later write does NOT
    /// double-inject). The marker is what the rewound socket op reads to return `Err("timeout")`.
    #[test]
    fn register_with_deadline_times_out_when_fd_never_ready() {
        let (mut client, server) = loopback_pair();
        let sched = mk_sched();
        sched.inflight.fetch_add(1, Ordering::Relaxed);
        let deadline = Instant::now() + Duration::from_millis(80);
        assert!(
            register(
                usize::MAX - 30,
                server.as_raw_fd(),
                Interest::Read,
                mk_fiber(),
                Arc::clone(&sched),
                no_cancel(),
                Arc::default(),
                Some(deadline)
            )
            .is_none(),
            "a non-cancel park registers (returns None)"
        );

        // Never write → only the deadline can wake it.
        wait_until(|| sched.lock().global.len() == 1, "timeout inject");
        assert_eq!(
            sched.inflight.load(Ordering::Relaxed),
            0,
            "inflight→runnable on timeout inject"
        );
        // The injected fiber carries the timeout marker so the rewound op returns Err("timeout").
        let timed_out = sched
            .lock()
            .global
            .front()
            .map(|f| f.ctx.poll_timed_out.load(Ordering::Relaxed));
        assert_eq!(
            timed_out,
            Some(true),
            "the timed-out fiber carries poll_timed_out == true"
        );

        // The fd was disarmed: making it readable now must NOT inject a second time.
        client.write_all(b"x").unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(
            sched.lock().global.len(),
            1,
            "timed-out fd did not double-inject"
        );
        drop(server);
    }

    /// D6c — readiness before the deadline WINS: a generous deadline, but the fd fires immediately, so
    /// the fiber is injected by the events loop (NOT the timeout sweep) with `poll_timed_out == false`.
    #[test]
    fn readiness_before_deadline_wins() {
        let (mut client, server) = loopback_pair();
        let sched = mk_sched();
        sched.inflight.fetch_add(1, Ordering::Relaxed);
        let deadline = Instant::now() + Duration::from_secs(30); // generous — readiness must win
        assert!(
            register(
                usize::MAX - 31,
                server.as_raw_fd(),
                Interest::Read,
                mk_fiber(),
                Arc::clone(&sched),
                no_cancel(),
                Arc::default(),
                Some(deadline)
            )
            .is_none(),
            "a non-cancel park registers (returns None)"
        );

        client.write_all(b"x").unwrap(); // fd readable at once
        wait_until(|| sched.lock().global.len() == 1, "readiness inject");
        let timed_out = sched
            .lock()
            .global
            .front()
            .map(|f| f.ctx.poll_timed_out.load(Ordering::Relaxed));
        assert_eq!(
            timed_out,
            Some(false),
            "a readiness wake does NOT set poll_timed_out"
        );
        drop(server);
    }

    /// D6c — a deadline already in the past fires near-immediately (poll-once semantics route through
    /// the caller, but the poller itself must still honor a past deadline rather than park forever).
    #[test]
    fn deadline_past_fires_immediately() {
        let (_client, server) = loopback_pair();
        let sched = mk_sched();
        sched.inflight.fetch_add(1, Ordering::Relaxed);
        let deadline = Instant::now(); // already due
        let start = Instant::now();
        assert!(
            register(
                usize::MAX - 32,
                server.as_raw_fd(),
                Interest::Read,
                mk_fiber(),
                Arc::clone(&sched),
                no_cancel(),
                Arc::default(),
                Some(deadline)
            )
            .is_none(),
            "a non-cancel park registers (returns None)"
        );

        wait_until(|| sched.lock().global.len() == 1, "past-deadline inject");
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "a past deadline fired promptly: {:?}",
            start.elapsed()
        );
        let timed_out = sched
            .lock()
            .global
            .front()
            .map(|f| f.ctx.poll_timed_out.load(Ordering::Relaxed));
        assert_eq!(
            timed_out,
            Some(true),
            "the past-deadline fiber carries poll_timed_out == true"
        );
        drop(server);
    }

    /// D6c — a socket TIMEOUT and a sleep TIMER both fire on the single poll thread: the socket-deadline
    /// fold in `next_timeout` did not break timer firing, and vice-versa. The socket fd never becomes
    /// ready (only its deadline wakes it); the timer fires on its own deadline.
    #[test]
    fn socket_timeout_and_timer_share_one_thread() {
        let (_client, server) = loopback_pair();
        let sched = mk_sched();
        sched.inflight.fetch_add(1, Ordering::Relaxed);
        let deadline = Instant::now() + Duration::from_millis(60);
        assert!(
            register(
                usize::MAX - 33,
                server.as_raw_fd(),
                Interest::Read,
                mk_fiber(),
                Arc::clone(&sched),
                no_cancel(),
                Arc::default(),
                Some(deadline)
            )
            .is_none(),
            "a non-cancel park registers (returns None)"
        );

        let (tx, rx) = std::sync::mpsc::channel();
        submit_timer(
            Instant::now() + Duration::from_millis(40),
            Box::new(move || {
                let _ = tx.send(());
            }),
        );

        // Both must complete: the timer sends, the socket times out and injects.
        rx.recv_timeout(Duration::from_secs(5))
            .expect("the timer fired alongside the socket timeout");
        wait_until(
            || sched.lock().global.len() == 1,
            "socket timeout inject under timer load",
        );
        let timed_out = sched
            .lock()
            .global
            .front()
            .map(|f| f.ctx.poll_timed_out.load(Ordering::Relaxed));
        assert_eq!(
            timed_out,
            Some(true),
            "the socket fiber timed out (marker set)"
        );
        drop(server);
    }

    /// Park a fiber of `sched` on `fd`, with `task_index` to tell the waiters apart.
    fn park(
        net: &NetPoller,
        sched: &Arc<MnSched>,
        (key, fd): (usize, RawFd),
        interest: Interest,
        task_index: usize,
        deadline: Option<Instant>,
    ) {
        sched.inflight.fetch_add(1, Ordering::Relaxed);
        let mut fiber = mk_fiber();
        fiber.task_index = task_index;
        let refused = net.register(
            key,
            fd,
            interest,
            fiber,
            Arc::clone(sched),
            no_cancel(),
            Arc::default(),
            deadline,
        );
        assert!(refused.is_none(), "a non-cancel park registers");
    }

    fn service() -> &'static NetPoller {
        SERVICE.get_or_init(NetPoller::new)
    }

    /// A poller with no poll thread: [`step`] gives it one event batch at a time.
    fn by_hand() -> NetPoller {
        NetPoller {
            inner: Arc::new(Inner {
                poller: Poller::new().unwrap(),
                registry: Mutex::default(),
                timers: Mutex::default(),
            }),
        }
    }

    fn step(net: &NetPoller) {
        let mut events = Events::new();
        net.inner
            .poller
            .wait(&mut events, Some(Duration::from_secs(5)))
            .unwrap();
        wake_ready(&net.inner, &events);
    }

    /// The `task_index` of each injected fiber, in order.
    fn injected(sched: &MnSched) -> Vec<usize> {
        sched.lock().global.iter().map(|f| f.task_index).collect()
    }

    /// Two reads on one fd: one event wakes the first only, and the re-arm fires for the second.
    #[test]
    fn an_event_wakes_one_reader_and_the_rearm_the_next() {
        let (mut client, server) = loopback_pair();
        let (net, sched) = (by_hand(), mk_sched());
        for i in [1, 2] {
            park(
                &net,
                &sched,
                (7, server.as_raw_fd()),
                Interest::Read,
                i,
                None,
            );
        }
        client.write_all(b"x").unwrap();
        step(&net);
        assert_eq!(injected(&sched), [1]);
        step(&net);
        assert_eq!(injected(&sched), [1, 2]);
        assert!(net.lock_registry().fds.is_empty(), "the last wake disarms");
        drop(server);
    }

    /// One event of a peer's reset wakes every waiter: no op can be served after it. Linux only, as
    /// kqueue reports the end of a stream per direction.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_hang_up_wakes_every_waiter() {
        let (client, mut server) = loopback_pair();
        let (net, sched) = (by_hand(), mk_sched());
        for i in 1..=3 {
            park(
                &net,
                &sched,
                (7, server.as_raw_fd()),
                Interest::Read,
                i,
                None,
            );
        }
        // A close with unread data resets the connection.
        server.write_all(b"x").unwrap();
        client.peek(&mut [0]).unwrap();
        drop(client);
        step(&net);
        assert_eq!(injected(&sched), [1, 2, 3]);
        drop(server);
    }

    /// A read and a write wait on one fd: writability wakes the write, and the read stays armed.
    #[test]
    fn a_read_and_a_write_wait_on_one_fd() {
        let (mut client, server) = loopback_pair();
        let (sched, key, fd) = (mk_sched(), usize::MAX - 50, server.as_raw_fd());
        park(service(), &sched, (key, fd), Interest::Read, 1, None);
        park(service(), &sched, (key, fd), Interest::Write, 2, None);
        wait_until(|| !injected(&sched).is_empty(), "write inject");
        assert_eq!(injected(&sched), [2], "nothing to read yet");
        client.write_all(b"x").unwrap();
        wait_until(|| injected(&sched).len() == 2, "read inject");
        assert_eq!(injected(&sched), [2, 1]);
        assert!(!deregister(key), "no waiter is left");
        drop(server);
    }

    /// A waiter that ends by its limit leaves the other one armed.
    #[test]
    fn a_timeout_of_one_waiter_leaves_the_other_armed() {
        let (mut client, server) = loopback_pair();
        let (sched, key, fd) = (mk_sched(), usize::MAX - 51, server.as_raw_fd());
        park(service(), &sched, (key, fd), Interest::Read, 1, None);
        park(
            service(),
            &sched,
            (key, fd),
            Interest::Read,
            2,
            Some(Instant::now()),
        );
        wait_until(|| !injected(&sched).is_empty(), "timeout inject");
        assert_eq!(injected(&sched), [2]);
        client.write_all(b"x").unwrap();
        wait_until(|| injected(&sched).len() == 2, "read inject");
        let timed_out: Vec<bool> = (sched.lock().global.iter())
            .map(|f| f.ctx.poll_timed_out.load(Ordering::Relaxed))
            .collect();
        assert_eq!(
            (injected(&sched), timed_out),
            (vec![2, 1], vec![true, false])
        );
        drop(server);
    }

    /// A drain takes the waiters of its own sched only, and the other one stays armed.
    #[test]
    fn a_drain_of_one_waiter_leaves_the_other_armed() {
        let (mut client, server) = loopback_pair();
        let (a, b, key, fd) = (mk_sched(), mk_sched(), usize::MAX - 52, server.as_raw_fd());
        park(service(), &a, (key, fd), Interest::Read, 1, None);
        park(service(), &b, (key, fd), Interest::Read, 2, None);
        drain_where(&a, &|_: &Fiber| true);
        assert_eq!((injected(&a), injected(&b)), (vec![1], vec![]));
        client.write_all(b"x").unwrap();
        wait_until(|| !injected(&b).is_empty(), "read inject");
        assert_eq!((injected(&a), injected(&b)), (vec![1], vec![2]));
        drop(server);
    }

    /// `deregister` (a `close`) wakes every waiter, each once.
    #[test]
    fn deregister_wakes_every_waiter() {
        let (_client, server) = loopback_pair();
        let (sched, key, fd) = (mk_sched(), usize::MAX - 53, server.as_raw_fd());
        for i in 1..=3 {
            park(service(), &sched, (key, fd), Interest::Read, i, None);
        }
        assert!(deregister(key));
        assert_eq!(injected(&sched), [1, 2, 3]);
        assert_eq!(sched.inflight.load(Ordering::Relaxed), 0);
        assert!(!deregister(key), "second deregister finds nothing");
        drop(server);
    }

    /// No readiness event → no inject: a registered-but-not-ready fd leaves the fiber parked.
    #[test]
    fn no_event_does_not_inject() {
        let (_client, server) = loopback_pair();
        let key = usize::MAX - 2;
        let sched = mk_sched();
        sched.inflight.fetch_add(1, Ordering::Relaxed);
        assert!(
            register(
                key,
                server.as_raw_fd(),
                Interest::Read,
                mk_fiber(),
                Arc::clone(&sched),
                no_cancel(),
                Arc::default(),
                None
            )
            .is_none(),
            "a non-cancel park registers (returns None)"
        );

        // No write → give the poller a chance to (wrongly) fire, then assert it did not. NOTE: this
        // fixed sleep can only mask a real bug (a false inject under load), never flake — do not
        // "tighten" it into a race.
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(
            sched.inflight.load(Ordering::Relaxed),
            1,
            "no data ⇒ fiber stays parked"
        );
        assert_eq!(
            sched.runnable.load(Ordering::Relaxed),
            0,
            "no spurious inject"
        );

        deregister(key); // clean up the registration (delete-before-drop) before `server` drops
        drop(server);
    }

    /// D6b — `drain_where` (the cancel/fault hook): every fiber of the family parked on `target`'s
    /// sockets is re-injected (so it resumes, observes the nursery cancel flag at `run_until`'s
    /// loop-top, and unwinds) and its fd disarmed; a fiber parked on a *different* sched is untouched.
    /// This is the fix for the documented hang — a faulting sibling can now abort an
    /// `accept`/`read`-parked peer.
    #[test]
    fn drain_family_reinjects_matching_and_disarms() {
        // The registry read of this test: a park of `sched` that a cancel of `family` wakes.
        fn any_parked(sched: &MnSched, family: &[usize]) -> bool {
            SERVICE
                .get_or_init(NetPoller::new)
                .lock_registry()
                .fds
                .values()
                .flat_map(|e| e.waiters())
                .any(|p| NetPoller::wakes(p, sched, &|f: &Fiber| f.woken_by(family)))
        }
        let (mut client_a1, server_a1) = loopback_pair();
        let (_client_a2, server_a2) = loopback_pair();
        let (_client_b, server_b) = loopback_pair();
        let sched_a = mk_sched();
        let sched_b = mk_sched();
        let (k_a1, k_a2, k_b) = (usize::MAX - 10, usize::MAX - 11, usize::MAX - 12);
        sched_a.inflight.fetch_add(2, Ordering::Relaxed);
        sched_b.inflight.fetch_add(1, Ordering::Relaxed);
        assert!(
            register(
                k_a1,
                server_a1.as_raw_fd(),
                Interest::Read,
                mk_fiber(),
                Arc::clone(&sched_a),
                no_cancel(),
                Arc::default(),
                None
            )
            .is_none(),
            "a non-cancel park registers (returns None)"
        );
        assert!(
            register(
                k_a2,
                server_a2.as_raw_fd(),
                Interest::Read,
                mk_fiber(),
                Arc::clone(&sched_a),
                no_cancel(),
                Arc::default(),
                None
            )
            .is_none(),
            "a non-cancel park registers (returns None)"
        );
        assert!(
            register(
                k_b,
                server_b.as_raw_fd(),
                Interest::Read,
                mk_fiber(),
                Arc::clone(&sched_b),
                no_cancel(),
                Arc::default(),
                None
            )
            .is_none(),
            "a non-cancel park registers (returns None)"
        );

        // TICKET-200 — the drain predicate's registry read: matched by sched AND family.
        assert!(any_parked(&sched_a, &[0]), "sched_a family 0 is parked");
        assert!(
            !any_parked(&sched_a, &[1]),
            "no fiber of family 1 is parked"
        );
        drain_where(&sched_a, &|f: &Fiber| f.woken_by(&[0]));
        assert!(!any_parked(&sched_a, &[0]), "the drain emptied family 0");
        assert!(
            any_parked(&sched_b, &[0]),
            "another sched's park is not drained"
        );

        // sched_a's two parked fibers were re-injected (inflight→runnable).
        assert_eq!(
            sched_a.lock().global.len(),
            2,
            "both sched_a fibers re-injected exactly once"
        );
        assert_eq!(
            sched_a.inflight.load(Ordering::Relaxed),
            0,
            "sched_a inflight drained"
        );
        // sched_b's fiber is a different nursery — left parked.
        assert_eq!(sched_b.lock().global.len(), 0, "sched_b fiber untouched");
        assert_eq!(
            sched_b.inflight.load(Ordering::Relaxed),
            1,
            "sched_b still parked"
        );

        // Disarmed: making a drained fd readable must NOT inject a second time.
        client_a1.write_all(b"x").unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(
            sched_a.lock().global.len(),
            2,
            "drained fd did not double-inject"
        );

        deregister(k_b); // clean up sched_b's registration before its server drops
        drop((server_a1, server_a2, server_b));
    }

    /// deregister (a `close` racing a pending park) re-injects the stranded fiber and disarms the fd,
    /// so a later readiness event does NOT inject it a second time. Pins the close-while-parked path
    /// (Risk #1: no lost fiber, no double-inject, no `inflight` leak).
    #[test]
    fn deregister_reinjects_and_disarms() {
        let (mut client, server) = loopback_pair();
        let key = usize::MAX - 3;
        let sched = mk_sched();
        sched.inflight.fetch_add(1, Ordering::Relaxed);
        assert!(
            register(
                key,
                server.as_raw_fd(),
                Interest::Read,
                mk_fiber(),
                Arc::clone(&sched),
                no_cancel(),
                Arc::default(),
                None
            )
            .is_none(),
            "a non-cancel park registers (returns None)"
        );

        assert!(deregister(key), "deregister found the pending park");
        assert_eq!(
            sched.inflight.load(Ordering::Relaxed),
            0,
            "re-injected (inflight→runnable)"
        );
        assert_eq!(
            sched.lock().global.len(),
            1,
            "fiber back on the run queue exactly once"
        );

        // The fd is now disarmed: making it readable must NOT inject a second fiber.
        client.write_all(b"x").unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(
            sched.lock().global.len(),
            1,
            "disarmed fd did not double-inject"
        );
        assert!(!deregister(key), "second deregister finds nothing");
        drop(server);
    }

    /// W15-1 — a park that arrives after the owning core's `closed` flag is set is refused, not armed:
    /// `register` returns the fiber unregistered instead of calling `poller.add` on an fd that `close`
    /// is about to (or already did) drop. Pins the second race window in `## Digest` (the "late
    /// register" case), independently of the `close`-vs-`deregister` reorder in `netio.rs`.
    #[test]
    fn register_refuses_a_closed_socket() {
        let (_client, server) = loopback_pair();
        let sched = mk_sched();
        sched.inflight.fetch_add(1, Ordering::Relaxed);
        let closed = Arc::new(AtomicBool::new(false));
        closed.store(true, Ordering::Release);
        let key = usize::MAX - 9;
        assert!(
            register(
                key,
                server.as_raw_fd(),
                Interest::Read,
                mk_fiber(),
                Arc::clone(&sched),
                no_cancel(),
                closed,
                None
            )
            .is_some(),
            "a park on a closed socket is refused, not armed"
        );
        assert!(!deregister(key), "the refused park left no registry row");
        drop(server);
    }

    /// TICKET-200 — a park whose scope's own flag is clear but whose ANCESTOR's flag is tripped (an
    /// `Executor`'s `cancel` over a job's nursery) is refused, the same as every other park path
    /// (DEC-118). An untripped ancestor still parks.
    #[test]
    fn register_refuses_a_park_under_a_tripped_ancestor() {
        let (_client, server) = loopback_pair();
        let sched = mk_sched();
        sched.inflight.fetch_add(2, Ordering::Relaxed);
        let ancestor = Arc::new(AtomicBool::new(false));
        let under = |a: &Arc<AtomicBool>| ScopeCancel {
            own: Arc::new(AtomicBool::new(false)),
            ancestors: vec![Arc::clone(a)],
        };
        let key = usize::MAX - 40;
        let park = |cancel| {
            register(
                key,
                server.as_raw_fd(),
                Interest::Read,
                mk_fiber(),
                Arc::clone(&sched),
                cancel,
                Arc::default(),
                None,
            )
        };
        assert!(
            park(under(&ancestor)).is_none(),
            "an untripped ancestor parks"
        );
        assert!(deregister(key), "the park left a registry row");
        ancestor.store(true, Ordering::Relaxed);
        assert!(
            park(under(&ancestor)).is_some(),
            "a park under a tripped ancestor is refused, not armed"
        );
        assert!(!deregister(key), "the refused park left no registry row");
        drop(server);
    }

    // ----- D6b timer fold: the former `timer.rs` thread's behavioral tests, now exercising the
    // merged poll loop (`submit_timer` + `fire_due_timers` on the single netpoller thread). -----

    /// A stopped timer never runs, and stopped entries leave the heap once they pass a quarter
    /// of it. A timer stopped before its push is never queued.
    #[test]
    fn stopped_timers_leave_the_heap() {
        let mut t = Timers::default();
        let far = Instant::now() + Duration::from_secs(3600);
        let stops: Vec<Arc<TimerStop>> = (0..100).map(|_| Arc::default()).collect();
        for s in &stops {
            t.push(far, Box::new(|| {}), Some(Arc::clone(s)));
        }
        for s in &stops[..25] {
            assert!(t.stop(s).is_empty());
        }
        assert_eq!(t.heap.len(), 100, "25 stopped of 100 is not past a quarter");
        assert_eq!(t.stop(&stops[25]).len(), 26);
        assert_eq!(t.heap.len(), 74);
        assert!(t.stop(&stops[25]).is_empty(), "a second stop is a no-op");
        let early: Arc<TimerStop> = Arc::default();
        assert!(t.stop(&early).is_empty());
        t.push(far, Box::new(|| {}), Some(early));
        assert_eq!(t.heap.len(), 74, "a stopped timer is never queued");

        let ran = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let now = Instant::now();
        let due: Arc<TimerStop> = Arc::default();
        for s in [Some(Arc::clone(&due)), None] {
            let ran = Arc::clone(&ran);
            t.push(
                now,
                Box::new(move || {
                    ran.fetch_add(1, Ordering::Relaxed);
                }),
                s,
            );
        }
        assert!(t.stop(&due).is_empty());
        while let Some(job) = t.pop_due(now) {
            job();
        }
        assert_eq!(ran.load(Ordering::Relaxed), 1, "the stopped due timer ran");
        assert_eq!((t.heap.len(), t.zombies), (74, 0));
    }

    /// A submitted timer fires on (or just after) its deadline — not early, not never.
    #[test]
    fn timer_fires_after_its_deadline() {
        let (tx, rx) = std::sync::mpsc::channel();
        let start = Instant::now();
        submit_timer(
            start + Duration::from_millis(80),
            Box::new(move || {
                let _ = tx.send(start.elapsed());
            }),
        );
        let elapsed = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("timer fired within 5s");
        assert!(
            elapsed >= Duration::from_millis(60),
            "timer fired too early: {elapsed:?}"
        );
    }

    /// A far-future timer must not delay a nearer one: the heap orders by deadline, so the sooner
    /// deadline fires first even when submitted second (and its `notify` re-bounds the poll wait).
    #[test]
    fn timer_nearer_deadline_fires_first() {
        let (tx, rx) = std::sync::mpsc::channel();
        let start = Instant::now();
        let tx_far = tx.clone();
        submit_timer(
            start + Duration::from_millis(400),
            Box::new(move || {
                let _ = tx_far.send("far");
            }),
        );
        submit_timer(
            start + Duration::from_millis(40),
            Box::new(move || {
                let _ = tx.send("near");
            }),
        );
        let first = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("a timer fired");
        assert_eq!(first, "near", "the sooner deadline must fire first");
    }

    /// Many concurrent timers all fire on the one poll thread (the point: N sleepers ≈ 1 thread).
    #[test]
    fn timer_many_all_fire_on_one_thread() {
        let (tx, rx) = std::sync::mpsc::channel();
        let n = 200;
        let start = Instant::now();
        for _ in 0..n {
            let tx = tx.clone();
            submit_timer(
                start + Duration::from_millis(50),
                Box::new(move || {
                    let _ = tx.send(());
                }),
            );
        }
        drop(tx);
        let mut got = 0;
        while rx.recv_timeout(Duration::from_secs(5)).is_ok() {
            got += 1;
        }
        assert_eq!(got, n, "every concurrent timer fired");
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "200 timers serialized instead of sharing one thread"
        );
    }

    /// D6b — a parked socket fiber and a batch of timers both complete on the single poll thread: the
    /// timer fold did not break fd injection, and fd readiness did not starve the timers (one thread
    /// genuinely serves both). The socket fires on data; the timers fire on their deadline.
    #[test]
    fn timer_and_fd_share_one_thread() {
        let (mut client, server) = loopback_pair();
        let sched = mk_sched();
        sched.inflight.fetch_add(1, Ordering::Relaxed);
        assert!(
            register(
                usize::MAX - 20,
                server.as_raw_fd(),
                Interest::Read,
                mk_fiber(),
                Arc::clone(&sched),
                no_cancel(),
                Arc::default(),
                None
            )
            .is_none(),
            "a non-cancel park registers (returns None)"
        );

        let (tx, rx) = std::sync::mpsc::channel();
        let start = Instant::now();
        for _ in 0..5 {
            let tx = tx.clone();
            submit_timer(
                start + Duration::from_millis(30),
                Box::new(move || {
                    let _ = tx.send(());
                }),
            );
        }
        drop(tx);

        client.write_all(b"x").unwrap(); // wake the socket fiber
        wait_until(
            || sched.lock().global.len() == 1,
            "socket inject under timer load",
        );

        let mut got = 0;
        while rx.recv_timeout(Duration::from_secs(5)).is_ok() {
            got += 1;
        }
        assert_eq!(
            got, 5,
            "every timer fired on the same thread that served the socket"
        );
        drop(server);
    }
}
