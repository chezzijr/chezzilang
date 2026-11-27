## 5. `Channel[T]` — a mailbox outside every heap

A `Channel[T]` is a **mailbox** with its own queue, shared by every task that holds a **handle** to
it. M3.2: the queue holds the values themselves, as Go's `chan T` does — a `send` copies one word (the
value, or the reference to its object), so the receiver gets the sender's object, not a copy.

```chezzi
ch := Channel[str]()       # construct; capitalized like Shared[T] / T?. Unbounded FIFO.
rch := Channel[int](0)     # RENDEZVOUS: send blocks until a receiver is already waiting (Go's make(chan T)),
                            # but a parked sender's value is visible to try_recv/wait: polls, not just recv
bch := Channel[int](2)     # BOUNDED: holds ≤2 queued messages; a 3rd `send` blocks until a `recv` frees a slot
ch.send(x)                 # x itself → channel queue (one word; an object is shared, not copied)
v := ch.recv()?            # the sender's value itself; `!RecvError` once closed and drained
opt := ch.try_recv()       # non-blocking poll: v if queued, None if empty
n := ch.len()              # current queued count
c := bch.cap()             # capacity: 2 here; 0 for a rendezvous Channel[T](0); -1 for an unbounded Channel[T]()
```

| Method | Signature | Notes |
|--------|-----------|-------|
| `send` | `send(self, v: T) -> None` | enqueue the value itself (M3.2); the sender MAY keep using it, and its later writes ARE seen by the receiver (one object, Go). On a **bounded** channel a `send` **blocks/parks** while the queue is at capacity (backpressure), resuming once a `recv` frees a slot. On a **rendezvous** channel (`cap == 0`) a `send` blocks until a receiver is already waiting. A blocked sender (rendezvous or full bounded) publishes its value as an OFFER, so a poll can take it, and `send` returns only once a receiver took it; `len()` does not count it |
| `try_send` | `try_send(self, v: T) -> bool` | **non-blocking** send: `true` once queued, `false` if the send can't proceed — the channel is **closed**, a **bounded** channel is **full**, or a **rendezvous** channel has no receiver already waiting. Never blocks/parks |
| `recv` | `recv(self) -> T!RecvError` | dequeue (FIFO); blocking surface (see below). `?v`, or `!RecvError` on every call once the channel is closed and drained, with no fault (see "Closing a channel") |
| `try_recv` | `try_recv(self) -> T?` | **non-blocking** poll: `?v` if queued, `None` if empty (or closed), or a value handed over by a parked rendezvous sender — never blocks, never faults, never suspends a fiber. Drain a mailbox without guarding on `len()` |
| `len`  | `len(self) -> int` | queued count — use to guard a `recv` |
| `cap`  | `cap(self) -> int` | capacity: `-1` for an unbounded `Channel[T]()`, `0` for a rendezvous `Channel[T](0)`, or the bound passed to `Channel[T](cap)` |
| `close` | `close(self) -> None` | idempotent; wakes every parked/demoted receiver (see "Closing a channel") |
| `trip` | `trip(self) -> None where T: bool` | permanent level-trigger latch ([§6c'](#6c-channeltrip--the-manual-level-trigger-latch)) |

- **Three shapes: unbounded, rendezvous, bounded.** `Channel[T]()` is an **unbounded FIFO** — `send`
  never blocks. `Channel[T](0)` is a **rendezvous** channel — `send` blocks until a receiver is
  already waiting (Go's `make(chan T)`; `try_send` declines with no waiting receiver). `Channel[T](cap)`
  (`cap > 0`; a negative `cap` is a runtime fault) is a **bounded** FIFO: a `send` blocks/parks once
  `cap` messages are queued and resumes when a `recv` frees a slot (Go's buffered channel).
  Backpressure changes *which* task runs *when*, never the value sequence a consumer sees, so a
  bounded or rendezvous channel gives the same value sequence at every worker count. A
  full/rendezvous `send` that no task can ever take blocks, and once every task is blocked the run
  ends with the **deadlock** report (below), not a silent over-fill. Under multi-sender contention,
  `try_send`'s full-vs-not decision is nondeterministic, the same class as `try_recv`'s
  `None`-vs-`?v` under contention.
- **One hand-off protocol (Go's `hchan` model).** A value is delivered at exactly one commit point,
  under the channel lock. A blocked sender (plain `send` or a `wait:` send arm, in any context, on a
  rendezvous or FULL bounded channel) publishes an OFFER; a receiver takes it (`recv`, `try_recv`,
  `for`, a `wait:` recv arm), and on a bounded channel a receiver that frees a buffer place moves the
  next parked offer into it in the same hold. A blocked rendezvous receiver publishes a SLOT; a sender
  (`send`, `try_send`, a `wait:` send-arm poll) fills it. `send` returns only once its value was taken,
  so a value is received exactly once and never by its own sender. `close()` closes every live offer
  (that sender faults `send on a closed channel`) but a value already taken stays delivered — a
  receiver that takes a parked sender's value and then closes lets that send complete, as Go prints
  `sent both`. A `wait:` publishes ONE pending record for all its arms, so the commit that moves a
  value also picks the arm. Pinned by `tests/channel_handoff_grid.rs`.
- **DIVERGENCE from Go: `Channel[T]()` is NOT `make(chan T)`.** Go's no-argument channel is the
  rendezvous shape; Chezzi's no-argument `Channel[T]()` is UNBOUNDED instead, and this is
  deliberate. A Go programmer porting `make(chan T)` should write `Channel[T](0)`, not
  `Channel[T]()`. Reach for `Channel[T](cap)` or `Channel[T](0)` by default: an unbounded channel lets
  a producer outrun a consumer with no backpressure at all.
- **`recv` on an empty channel BLOCKS** until a sibling sends. The run faults `deadlock` only when
  every task of the run is blocked: one global check, Go's own detector (`fatal error: all
  goroutines are asleep - deadlock!`). A run-wide count of the tasks that are not asleep drops to 0
  while tasks are still alive, and the run ends with `deadlock: every task is blocked`, then every
  task listed at its wait (`05-cancel.md`, the deadlock report). A task running, runnable, asleep
  on a timer, or waiting on IO, stdin or a C call is awake. A `spawn`ed producer is already running
  when the body reaches its `recv`, so Go's plainest channel idiom works verbatim.

  ```chezzi
  ch := Channel[int]()
  spawn:
      ch.send(1)
  print(ch.recv())     # 1
  ```

  **The deadlock fault is FATAL, like Go.** Go's `fatal error: all goroutines are asleep -
  deadlock!` cannot be recovered, and neither can Chezzi's: `recover:` does not catch it, and the
  program aborts at rc=1 with the report:

  ```chezzi
  ch := Channel[int]()
  r := recover:
      parallel:
          spawn:
              v := ch.recv()
          spawn:
              v := ch.recv()
  print("unreachable")   # the `recover:` never binds `r`; rc=1
  ```

  ```text
  runtime error (<file>:3:5): deadlock: every task is blocked
    task 1: waiting for a nursery join at <file>:3:5
    task 2: recv() on an empty channel at <file>:5:18
      at <spawned task> (called at <file>:4:9)
    task 3: recv() on an empty channel at <file>:7:18
      at <spawned task> (called at <file>:6:9)
  ```

  | fault | recoverable? |
  |---|---|
  | value and operation faults (index, overflow, `panic`, IO, call depth) | yes |
  | scheduler and whole-program faults (deadlock; `os.exit`, `--max-heap`/`--timeout`) | no |

  A lock cycle (two tasks that take two `Shared` guards in opposite order) and a re-lock (`s.update`
  inside its own `s.update`) are not faults of their own: the tasks block, as Go's `sync.Mutex`
  does, and once every task is blocked the one check reports them at their `update` lines
  (`waiting for the Shared guard`).

  **A partial deadlock is not reported.** If some tasks are stuck while another still runs (a loop,
  a ticker, a server), the run hangs, as in Go. `chezzi test --timeout` is the backstop.

  No task runs its `defer`s on a fatal deadlock: the frames are dropped where they stand, as Go's
  `fatal error` does ([05-cancel.md](05-cancel.md#6e-stdcancel--cooperative-cancellation--timeouts),
  "a genuine deadlock does not run `defer`s"). A cleanup that blocks forever after a fault or a
  cancel, with every task asleep, is the deadlock, and the fault text is not printed (Go: a
  panicking goroutine blocked in a deferred call ends `all goroutines are asleep`).

  **What the deadlock report names.** Every task of the run, each at its own wait with its frames,
  joins included: main at a `parallel:` block's end is `waiting for a nursery join`, main at
  `shutdown()` or `t.get()` is `waiting for an Executor join`. Order: main is task 1, a task before
  the tasks it spawned, Executor jobs after every run task. The error's position is task 1's site.
  `chezzi test` decides it per test: the deadlocked test fails with the listing, its tasks are
  dropped without their `defer`s, and the rest of the file runs; a `Shared` guard one of those tasks held is released
  `CUT`. How the count is kept without false faults:
  [`concurrency-runtime.md`](../../design/concurrency-runtime.md#the-deadlock-check).

  A wait that cannot block where it is at all (the inline `parallel:` builder when the OS refused its
  thread) faults at once with `deadlock: <wait>: <why>`, an ordinary recoverable fault.
- **A send shares, as Go's does** (M3.2). A sender that keeps using the value it sent is legal: both
  sides hold the one object, and a write by either is seen by the other. Measured: `ch.send(xs)`
  then `xs.push(3)` hands the receiver `[1, 2, 3]` (Go: a map sent, then written, is received with
  the write). Two tasks that write one object with no lock race: a race is the user's bug, as in Go.
- **A `Channel` is a value like any other** — pass a `Channel` over a `Channel` for reply channels.
- **`try_recv() -> T?`** is the non-blocking sibling of `recv`: it pops or returns `None` and never
  blocks, faults, or suspends a fiber. `recv -> T!RecvError` stays primary; reach for `try_recv` to poll
  without guarding on `len()`. On a rendezvous channel, `try_recv` also takes a value handed over by a
  parked rendezvous sender — matching Go's `select`/`default` against a parked sender — and the same
  is true of a `wait:` recv arm.

### Closing a channel

- **`for v in ch:`** — blocking iteration; drains buffered + future values, ends cleanly when
  closed-and-drained (Go's `for v := range ch`).
- **`close()`** — idempotent, wakes every parked/demoted receiver.
- **`send` after close → faults** `"send on a closed channel"`.
- **`recv` on a closed channel drains buffered values first**, then returns `!RecvError` on every
  later call, with no fault. `RecvError` is a prelude struct (no import); its `error()` is
  `receiving on a closed channel`. This is Rust's `Receiver::recv` returning a `RecvError` and Go's
  `v, ok := <-ch` → zero, `false`. Handle it like any `T!E`:

  ```chezzi
  fn take(ch: Channel[int]) -> int!RecvError:
      v := ch.recv()?              # pass the close up
      return v * 2

  fn drain(ch: Channel[int]) -> int:
      n := 0
      while true:
          v := ch.recv() else: break   # leave on close
          n += v
      return n

  done := Channel[bool](1)
  done.close()
  match done.recv():
      ?v: print("got", v)
      !e: print(e.error())       # receiving on a closed channel
  _ := done.recv()                 # wait for a signal (a close also ends the wait)
  ```

  A bare `ch.recv()` statement warns: it discards a `T!E`. Write `_ := ch.recv()` to wait and drop
  the value.
- **A `wait:` recv arm on a closed channel is ready** and binds the same `!RecvError` (its binding is
  `T!RecvError`, what `recv` returns). It is picked like any ready arm, in source order, after the
  buffered values drain; in a loop it fires on every pass until a guard switches it off (Go's `select`
  picks `<-closed` the same way). Rules and examples:
  [04-timer-wait.md](04-timer-wait.md#6d-wait--racing-multiple-channel-receives).

  ```chezzi
  done := Channel[bool](0)
  done.close()
  wait:
      _ := done.recv(): print("closed")   # picked: a closed arm is ready
      _ := Channel[int](0).recv(): pass
  ```
- `try_recv` reads a closed channel as `None`; `try_send` returns `false`.
- A `Channel[T]` is an `Iterable[T]`: `for v in ch`, a comprehension and `List.from_iter(ch)` / `Set.from_iter(ch)` drain
  it until it is closed and empty (Rust `rx.iter().collect()`, Go `for v := range ch`), so `List.from_iter(ch)`
  blocks until a sender closes it.

### 5a. `std.concurrency.pmap` — scoped parallel map (the ergonomic wrapper)

The report-channel + one-`spawn`-per-element + join + reassemble pattern is common enough that
`std.concurrency.pmap` bakes it in (pure Chezzi over a `parallel:` nursery + `Channel`):

- `pmap[T, U](xs, f) -> List[U]` — spawn a task per element, run `f` in parallel, results in
  **submission order**.
- `pmap_limited[T, U](xs, f, limit) -> List[U]` — same, capping in-flight `f`-executions at `limit`
  via a channel-as-semaphore token bucket (also the standard **concurrency limiter**; `limit > 0`).

Both live in the **submodule** `std.concurrency.pmap`, not on `std.concurrency` itself, so the
spelling is `import std.concurrency.pmap` then `pmap.pmap(xs, f)` / `pmap.pmap_limited(xs, f, n)` —
`concurrency.pmap(...)` is a `module 'concurrency' has no member 'pmap'` type error.

Determinism comes from reassembling by submission INDEX (`sort_by_key`), never completion order — so
the result is byte-identical at every worker count. The nursery lives inside the helper and joins
before the collect (a task can't outlive the call); each task holds `f` by handle (M3.4).
See [`stdlib.md`](../stdlib/01-builtins.md) for signatures.

### 5b. `std.concurrency.Task` — result handles for `Executor` work

`Executor.submit[T](f: fn() -> T) -> Task[T]` is the one submit form. Its `Task` wraps a cap-1 channel
that carries the outcome (`?value` or `!message`). That channel is **sealed**: its outcome is written
once, and every `recv` returns that one value (M3.2: by handle) and takes nothing, so `len()` stays
`1` and every reader shares the same outcome object. Do not iterate it with `for` (it never ends); to collect several outcomes keep
a list of `submit` channels. Two writers can seal it, and the first wins: the job body seals
the value of `recover: f()`, and the job transition seals
`!"task cancelled: cancel() stopped it before it finished"` when it drops a held job or a job
ends cut (see [Job states](08-executor.md#job-states)). The `Task` handle is a
future-style handle (every copy of the handle, in any task, reads the same channel):

- `ex.submit(f) -> Task[T]` — submit `f` detached, get a handle. The work starts at the `submit` and
  is waited for by `shutdown()` (or the program-exit join). Read the result AFTER that call. It is the
  one submit form: `Task[None]` for a job with no value.
- `Task.get() -> T!` — block until the outcome lands, then return it as a value; idempotent, and the
  same answer in every task. Every handle, in any task, gets the same object back each call (M3.4:
  a task holds the parent's handle, not a copy). `get()` never faults: a job that returned `v` gives `?v`, and a job
  that faulted gives `!message` with the job's own fault text (CPython's `Future.result()`, with a
  `T!` in place of a raise) — handle it with `match`, `else e:` or `?`. M3.2: it is the job's own
  error, so `origin()` gives the job's fault site, as a local `recover:` does
  (CPython: the future's exception keeps its traceback). A refused or cancelled Task's error has none. A job fault appears ONLY here: `shutdown()` returns normally (measured: `shutdown ok`,
  then `get()` gives `!boom`) and a job fault never cancels a sibling. A task `cancel()` cancelled
  gives `!"task cancelled: cancel() stopped it before it finished"` at once, never hangs (CPython:
  `CancelledError`), and `done()` is `true`. When `f` itself returns a `T!E`, `get()` is `(T!E)!`: the
  outer layer says whether the job faulted, the inner one is the job's own result.
- `Task.cancel() -> None` — cancel this job: drop it when held, cut it at its next cancellation point
  when running, and settle `get()` with the cancel text. A job that already returned keeps its value.
- `Task.done() -> bool` — non-blocking readiness poll; `true` once the job has finished, faulted or
  not. It reads `concurrency.is_settled(ch)`, so it never reads `false` after `true`.

Canonical shape: submit all → `shutdown()` → `.get()` each. **Determinism rule:** a task's value is
deterministic (`f()`); only its *timing* varies at runtime, so `.get()` is byte-identical across runs
**as long as you await in a fixed (submission) order**. There is deliberately **no**
`join_next()`/select-on-completion — completion order is nondeterministic and would break that
determinism.

### 5c. `std.concurrency.broadcast` — one sender, many receivers

`Broadcast[T]` is a pub/sub channel with the tokio `broadcast` contract. It is written in Chezzi
over `Channel`, `Shared` and `AtomicInt`; the runtime has no broadcast code.
`import Broadcast, BroadcastError, Receiver, Lagged from std.concurrency.broadcast`.

| Call | Signature | Behaviour |
|---|---|---|
| `Broadcast[T].new(cap)` | `new(cap: int) -> Broadcast[T]` | Each receiver holds at most `cap` values. A `cap` below 1 faults `Broadcast capacity must be at least 1, got <cap>` |
| `subscribe` | `subscribe(self) -> Receiver[T]` | A receiver for every value sent after this call, in send order. After `close` it is closed and empty |
| `send` | `send(self, v: T) -> None` | Does not wait for receivers; it waits only while another `send`, `subscribe` or `close` holds the hub guard. Every receiver gets `v` itself, by handle (M3.3), as from a channel. A full mailbox drops its oldest value. With no receiver the value is dropped. After `close` it faults `send on a closed Broadcast` |
| `close` | `close(self) -> None` | Idempotent. Every receiver's `for` ends after the values already sent |
| `Receiver.recv` | `recv(self) -> T!BroadcastError` | Blocks. `?v`, or `!BroadcastError.Lagged(l)` when the broadcast dropped `l.missed` values before the next one. On a closed and drained broadcast it gives `!BroadcastError.Closed` on every call, with no fault (tokio `RecvError::{Closed, Lagged}`). `error()` is `receiving on a closed channel` for `Closed` and the `Lagged` message for `Lagged` |
| `Receiver.try_recv` | `try_recv(self) -> (T!Lagged)?` | Never blocks. `None` when no value waits, when another task is inside a receive on this receiver, or when the broadcast is closed and drained |
| `for r in rx:` | `r: T!Lagged` | `?v` or `!Lagged(missed)`, until the broadcast is closed and drained. `Receiver[T]` is an `Iterable[T!Lagged]` |

A receiver that falls behind loses its oldest values. Its next receive reports the count, then
continues with the oldest value still held (tokio `RecvError::Lagged(n)`):

```chezzi
b := Broadcast[int].new(2)
rx := b.subscribe()
for i in 1..6:
    b.send(i)
print(rx.recv())     # !Lagged(Lagged(missed=3))
print(rx.recv())     # 4
b.close()
_ := rx.recv()       # 5
print(rx.recv())     # !Closed
```

`Broadcast` and `Receiver` cross `spawn`, `parallel:` and an `Executor` job as shared handles, as a
`Channel` does. Two tasks that read one `Receiver` compete for its values: each value reaches
exactly one of them, as with a `Channel`, and a `Lagged` report counts only the values the broadcast
dropped. A receive holds the receiver for its whole step, so `try_recv` returns `None` while another
task is inside a receive. Give each reading task its own `subscribe()` to get every value. Nothing
unsubscribes a receiver; one that stops reading keeps at most `cap` values. A hand fan-out over a
list of channels blocks the publisher on the first full mailbox; `Broadcast.send` drops that
receiver's oldest value instead.

### 6c'. `Channel.trip()` — the manual level-trigger latch

`trip()` is the one native primitive `std.cancel` needs. It flips a permanent latch on a channel: the
channel then reports ready (`recv`/`try_recv`/`wait` → `true`) on **every** call thereafter, fanning
out to any number of receivers — like a passed `timer` deadline, but flipped on demand. (An ordinary
`Channel[bool]` can't be a fan-out `done()`: one `recv` takes each value, so a value reaches one
receiver once.) `trip()` is idempotent and reuses `close()`'s wake fan-out (minus the `closed` flag, so a
`wait:` arm binds `?true` rather than the `!RecvError` of a closed channel). See `examples/channel_trip.chz`.
