## Blocking-context table

Every blocking op asks ONE table how to block in the running context: `block::mode(ctx, spec)` in
`src/vm/block.rs`. `block::tests::every_cell_matches_the_table` pins every cell, and
`tests/blocking_context_grid.rs::grid_every_op_in_every_context` runs every op in every context at
T=1, T=2 and T=0 against the Go answer. Changing a cell means changing `block::mode`, its unit test and
this table in one commit.

The steps a wait takes come from one more table, `block::wait_steps(spec, ctx)`. `Vm::wait_begin`
takes steps 2 and 3 once at the start of the wait and `Vm::wait_end` undoes them at its end (an in-place channel or `wait` loop returns to its caller between ticks, so it brackets each tick) (Go
`entersyscall` / `exitsyscall`); the one wait door, `Vm::wait_door`, takes step 1 on each tick:

| step | when |
|---|---|
| 1. detach the thread from the run's one heap | every wait |
| 2. hold no runner permit for the whole wait, and give a `parallel` body's runner slot to its sched | every row of the table below but `extern`, when the thread holds one; the end takes a free permit first, else queues |
| 3. demote (hand the runner slot to a replacement) | the `D` cells below; a nursery join hands its slot over in its own joiner, in its `D` cell |

The run's one deadlock check does not read this table. It reads one run-wide count of the tasks
that are not asleep, which changes only when a task starts, parks, is woken or ends (Go's
`checkdead`). A parked fiber is asleep: a channel, `wait`, guard or join wait parks it. A task
that waits in place stays awake: a stdin read, a demoted wait (an FFI callback, a map/set probe
hook), a blocking native, a socket, a C call. A pending timer counts as awake while a task waits on it and it has not fired, so a
`wait` whose timer arm is live returns at the deadline, as Go's `select` with `time.After` does.
When the count reaches 0 with tasks alive, the run ends with `deadlock: every task is blocked`
([02-channel.md](02-channel.md)). `tests/wait_counts_grid.rs` runs each wait kind in each context as
a deadlock and as a live program, and `tests/awake_count_grid.rs` pins the count itself.

A guard wait takes the permit back in the middle, before it takes the guard (a thread that took the
guard first would park the guard's owner behind permit holders), and gives it back again if it loses
that race. A thread in a loop of in-place channel ticks that a waker queued for a permit passes
that turn on before its next tick, so the queue never stalls behind it.

A short wait with no row (a regular-file syscall, a `stat`, a permit take) keeps its permit. The
garbage collector stops every attached thread and treats a detached thread as stopped. A blocking
call that keeps its attachment hangs the next collection. Known limit: a CPU-bound inline native
delays a stop until it returns (a C call runs detached, so it does not). The model is in
[`01-model.md`](01-model.md).

An `extern` C call (`WaitSpec::Extern`, `block::Permit::Watched`) keeps its permit and stamps its
thread's slot (Go `entersyscall`). The `chezzi-sysmon` thread (`src/vm/sysmon.rs`, Go `sysmon`)
starts at the first C call and reads every slot each tick: 20 us, doubled to 10 ms while nothing is
retaken. A call it sees on two ticks, while a thread waits for a permit or the caller's sched has a
queued fiber, is retaken: the watcher releases the permit for the thread, and for a worker it starts
the replacement worker a demote would start (armed once per worker). So at `CHEZZI_THREADS=1` a sibling
runs during a long C call, as Go 1.27 at `GOMAXPROCS=1` does. The call takes a permit back at its
return, and a C callback takes one back before its Chezzi code runs (Go `exitsyscall`). A halt that
arrives during the call (a cancel, a child's fault, `os.exit`) is delivered at the return, as for a
blocking native; no ancestor interrupts a running C call. The watcher runs under `CHEZZI_SCHED_SEED`
too: a C call that lasts longer than one watcher tick (20 us) is a wall-clock event, as a timer is,
so a seeded replay is exact only for C calls shorter than one tick.

Contexts:

| context | what it is |
|---|---|
| **Park** | a fiber with no host frame under it. Every party that runs Chezzi code is a fiber (`main` is fiber 1, a `spawn` task, a pool job), and every callback runs as a frame on it, so its waits are **Park** too: a hook, an operator, a nested `==`/`!=`/`in`/`str`/`<` walk (`contains`, `index_of`, `unique`, `dedup`, `sort`, `sort_by_key`, `min`/`max`, `x.eq(y)`, `x.str()`, `x.compare(y)`, `print`, an f-string, a failed `assert`'s operand text), a HOF callback (a native callee such as `xs.map(time.sleep_ms)` included), a sort comparator, a `T.from_iter(it)` or `ch.iter()` drain, a `json.decode` `default` thunk, a `Shared`/`RwShared` closure, a generator body and every `defer` drain, a hard-halt one (`--timeout`, `--max-heap`, a cancel) included |
| **Reentered** | a fiber with a host frame under it: an FFI callback (a C frame is under it, as under Go's cgo callback), a map/set probe hook (`hash`, or a key's `eq` during a lookup or set algebra), or a `defer` drain under one of those. An `Inline` native or a builtin (`ord`, `chr`, `panic`) still runs its callee nested, but none of them can wait or call user code |

Modes:

| mode | meaning |
|---|---|
| P | park the fiber on the op's own bucket |
| D | demote: block in place, hand the runner slot to a replacement worker |
| I | block this thread in place, keeping its runner slot |

| wait (`WaitSpec`) | Park | Reentered | `will_return` |
|---|---|---|---|
| `recv` (empty) | P | D | no |
| `timer(ms).recv()` | P | D | yes |
| full `send` | P | D | no |
| `wait` (recv arms) | P | D | no |
| `wait` with a send arm | P | D | no |
| `wait` with a timer arm | P | D | yes |
| `wait` with timer + send arms | P | D | yes |
| `sleep_ms` | P | D | yes |
| blocking native (`fs`, `io` on a whole file) | P | D | yes |
| stdin (`io.input`, …), a `File` on a FIFO, pipe or device | D | D | yes |
| socket `accept`/`read`/`write`/`recv_from`, the handshake of `net.connect`, a call of `std.request` or `std.process`, a read or a write on a child's pipe, `Child.wait_child()`, `ffi.wait_readable`, `ffi.wait_writable` | P | D | yes |
| `Shared` update guard | P | D | no |
| a pool's `shutdown()` (a channel wait) | P | D | no |
| `parallel` nursery join | P | D | no |
| `extern` C call (the watcher hands over a long call's permit) | I | I | yes |

A program that waits on a `signal.notify` channel is no deadlock: the daemon that fills the channel
waits in a socket `read`, which counts as awake.

A fiber's nursery join in the Reentered context hands its runner slot to a replacement worker and
waits; it runs no other fiber on its stack, because that fiber could wait for something only the
buried frame can give.

How `will_return` drives the deadlock accounting, and the cells judged against Go 1.27:
[`concurrency-runtime.md`](../../design/concurrency-runtime.md#blocking-table-accounting).

**Deliberate differences from Go**, each a hang cell of the table:

- A wait in the Reentered context (an FFI callback, a user `hash`/`eq` in a map/set probe) blocks in
  place and stays awake, so with nothing that can satisfy it the run HANGS, where Go faults (Go has
  no such case). Every other wait parks, and its deadlock is reported: `recv/main_cb/Nothing`
  (`[0].map(op)`), `recv/main_defer/Nothing`, a wait in a nested `==`/`str`/`<` hook, a
  `json.decode` default and a hard-halt `defer` drain alike (plan `2026-11-18-every-wait-parks`).
  What still hangs is `docs/contributing/backlog.md` W23-1, pinned by the `Residual` kind of
  `tests/callback_park_grid.rs` (`map_key_hash`).

---

### Sockets and the pipes of a child — where a would-block op blocks

A fiber parks on the netpoller: `main`, a `spawn`/`parallel` task and a pool job alike. An op on a
socket, or on the `stdin()`, `stdout()` or `stderr()` of a `process.Child`, **blocks its thread in place** only
in the Reentered context (an FFI callback or a map/set probe hook), and demotes the worker first: a
replacement worker runs the other fibers. Use `spawn`/`parallel` for socket work.

- **Any number of tasks may wait on one handle**, for reads and for writes, as in Go: two tasks in `accept()`
  on one listener get one connection each, and one task may read a socket while another writes to it.
- **One task at a time should write to a socket or a pipe.** A big write goes in blocks, and the blocks of
  two writes at once may mix (Go holds a lock for the whole write).
- **One task at a time should read text from a socket** (`read`): what one read took and did not give waits
  in the socket for the next, so of two readers one may get a part of a character, or wait although
  there is text. `read_bytes` is safe. The same holds for
  the lines of any stream.
- **A cancel or a sibling's fault ends each such wait**, `chezzi test --timeout` too. A `close()` of the
  handle ends it with an `!e` (below); of a child's pipes only `stdin()` has a `close()`.

- **On top-level `main`, an untimed op has NO escape but a signal.** SIGINT ends the program, or a task that waits
  on `signal.notify([signal.INT])` closes the socket. The other escapes are the op's own
  limit (`sock.set_timeout(?ms)`, `accept(?ms)`), the run's `--timeout`, and cancellation. Under `chezzi run` two of those three do not
  exist: `--timeout` is a **`chezzi test` flag only** (`chezzi run --timeout=500 f.chz` →
  `chezzi run: unknown flag '--timeout=500'`), and `main` has no scope, so there is no cancel flag to
  trip. `accept()`/`read()`/`write()` on `main` with no limit therefore blocks forever on an fd
  that never becomes ready — Go-identical. Set a limit when you need a bound.
- **A socket-blocked `main` is awake, so no deadlock is reported** while its op is
  outstanding — for a never-ready fd, permanently. `main` in `accept()` plus a pool job blocked
  on a `Channel` nothing can send: Chezzi prints `listening` and hangs (rc=124). Go hangs identically —
  an open socket is a runnable party, so `all goroutines are asleep` never fires (measured, rc=124).
- **Closing a `Socket`/`Listener` from another task wakes every op that is parked on it with an `!e`**
  naming the closed resource (`"<op> on a closed listener|socket"`), Go's `Close`
  cancelling a blocked `Accept`/`Read` — it never hangs or crashes the netpoller.

A `Kind::HostWait` native (the `std.io` stdin readers) demotes the worker and gives its slot back for
the read, direct or inside a callback, so a runnable sibling runs while stdin is withheld, as under
Go's `sysmon`. An `io.create`/`io.append`/`io.open` handle on a FIFO, a pipe or a device does the same
for each open, write, flush, read and close that reaches the fd, so the task on the other end runs,
also at `--threads=1` (Go: a blocking syscall hands off its P). A handle on a regular file keeps the
fast path: its syscalls answer at once. A `print` or `str` of such a handle while another task holds
it in a blocked syscall waits the same way, so the task on the far end of the FIFO still runs at
`--threads=1`. A `close()` of the handle ends a read or a write of another task that waits on it, with the
error of a closed file (Go `os.File.Close`).

---

### 6g. Checking your own program for schedule-dependence

Run the program at more than one worker count and diff:

```sh
chezzi run tests/golden/concurrency/concurrent_jobs.chz > a.txt
CHEZZI_THREADS=2 chezzi run tests/golden/concurrency/concurrent_jobs.chz > b.txt
diff a.txt b.txt
```

The repo's own standing gate does this over `tests/chz` (`tests/chezzi_threads_cli.rs`).
`CHEZZI_THREADS=1` is one CPU runner (1.00 cores, vs 1.91 at `=2`), so the diff compares a serialized
run against a concurrent one. A difference is a **signal to investigate**, not automatically a bug: it
can be an order-dependence / race / scheduler fault, *or* a **non-deterministic cross-task print
order**, which `chezzi run` does not promise
([Output ordering](01-model.md#output-ordering-streaming-cli-vs-buffered-sink)). Compare a line SET, or
make the program deterministic by construction, before calling a diff a defect. A seeded scheduler
(`CHEZZI_SCHED_SEED`, `schedfuzz`) is in [`dev-commands.md`](../../contributing/dev-commands.md).

## 7. What crosses a task boundary

**The model — a task shares the parent's values (the Go rule).** A `spawn`ed task, a `spawn`
block and a pool job hold the values they get by handle, as a goroutine does: a captured
local is one cell the task and the parent share (a loop variable gets a cell per iteration), and a
`spawn f(xs)` argument, a `spawn obj.m()` receiver and a job's captures are the parent's objects
(M3.4). A module global is the run's one copy (M3.1). A value sent over a `Channel`, stored in an
`Atomic` or returned through a `Task` is the sender's object (M3.2), and a `Shared` / `RwShared`
box holds one value behind its guard (M3.3). Nothing that a task gets is a copy.

> **One-sentence mental model:** a task sees the parent's objects; order every write another task
> reads with a join, a `Channel` or a box (`Shared[T]`, `RwShared[T]`), or the two tasks race, and a
> race is the program's bug (Go).

```chezzi
fn fill(m: Map[int, int], done: Channel[int]) {
    m[2] = 2
    done.send(1)
}

fn main() {
    xs: Map[int, int] = {}
    n := 0
    done := Channel[int](1)
    parallel {
        spawn {
            _ := done.recv()     # the channel orders the two writes to xs
            xs[1] = 1
            n = 5
        }
        spawn fill(xs, done)
    }
    print(xs.len(), n)       # 2 5, as in Go (no race under go run -race)
}
main()
```

`tests/chz/spec/spawn_handle_test.chz` pins the rule against the equivalent Go program.

### Every value crosses

Every value crosses a task boundary, by handle. A **module namespace** is not a value: `spawn take(math)` is the same
compile error as `take(math)` (`module 'math' is not a value`), as Go rejects `go take(math)`
(`use of package math not in selector`). The concurrency handles (`Channel`, `Atomic[T]`,
`AtomicInt`, `Shared[T]`, `RwShared[T]`) and the fd under a file, a socket or a child process carry
one core that lives outside every heap; every other value is an object of the
run's one heap. `File`, `Socket`, `Listener`, `UdpSocket`, `Child`, `Executor` and `Task` are plain std structs
over such handles, so they cross the same way: the handle is copied, its channels and boxes stay shared (TICKET-289).

### Writes from a task

A task's write to a value it shares with the parent lands on that value: a reassigned captured
local, a `push` on a captured list, a field store on a spawned receiver, a write a callee makes to
its argument. The parent reads it after the join:

```chezzi
struct Counter {
    n: int
    fn bump(self) { self.n += 1 }
}

c := Counter(0)
parallel {
    spawn c.bump()
}
print(c.n)                   # 1
```

Two tasks that write one value without a join, a `Channel` or a box between them race. The race is
memory-safe ([§2](01-model.md), "Data races"): a wrong value, a missed map hit or an
out-of-range task fault, never a VM panic. No check error and no run-time fault guards a task's
write.

### Generators

A live generator is an object like any other: a task that gets one drives the parent's generator,
so the parent's `next()` after the join continues where the task left it. Two tasks that drive one
generator at once race; the one that calls `next()` while the other runs the body faults
`generator already running` (CPython: `ValueError: generator already executing`), and `recover`
catches it.

## 8. Daemon / background tasks

A `spawn` that is not directly in a `parallel` block ([§3](01-model.md#nursery-scoping-rules)) is a
**daemon**, as with Go's `go f()`. Nothing waits for it:

```chezzi
import std.time

fn tick() {
    defer print("never printed")
    time.sleep_ms(2000)
}

spawn tick()
time.sleep_ms(50)
print("main ends")      # the only line printed; rc=0
```

- **The main task's end kills a daemon, and its `defer`s do not run** (Go). The main task is the
  entry module's top level, so a `fn main()` that returns while the top level runs on ends nothing.
  A daemon parked at that point is not a deadlock.
- **A daemon's fault ends the run**, as a panicking goroutine ends a Go process.
- **A parent's fault or cancel does not reach a daemon.** A `recover` that catches the parent's
  fault leaves the daemon running.
- **A deadlock counts daemons.** When every task is blocked, daemons included, the run ends with
  the deadlock report, which lists them.
- **A daemon that returned keeps no memory.** The next daemon reuses its slot, so a server that
  starts daemons forever holds slots only for its peak of live daemons.

#### Daemons under `chezzi test`

- A test's daemons are cancelled at the end of that test and their `defer`s run, so a daemon a test
  leaks cannot reach the next test. Go has no such end. The exception is a deadlock, which runs no
  `defer` (see the last item).
- A daemon belongs to the innermost test that started it. Its fault ends that nested test alone, and
  the test around it goes on.
- A daemon from a `*_test.chz` module top level lives until the end of the file, so one server can
  serve every test.
- A test daemon's fault errors that test only, and the file's daemons keep running. A fault while
  the body runs cuts the body. A fault while a `cleanup` runs does not cut it: the cleanup and the
  daemons it starts still run to their end.
- A file daemon's fault ends the file: the running test errors and no later test starts. The
  summary counts the tests it stopped: `(2 not run: a file daemon faulted)`, and `--errors=json`
  totals carry `not_run`. A run with such tests fails. A `--fail-fast` stop counts no `not run`. A
  file daemon that has not run when the file ends never faults (Go: a goroutine that never ran
  never panics).
- **Every fault is reported once, on its owner's row.** The first fault of a test sets its verdict.
  Each later one is listed under it as `  also <STATUS> (<file:line:col>) <msg>`, then its frames:
  a daemon's fault that lands after the test failed, a `cleanup` that fails after the body did,
  a `defer` that faults while a daemon's fault unwinds the body. The counts stay one per test.
  The prefix `cleanup failed:` names only a cleanup's own fault; a daemon's fault reads as its own message plus its frames. A daemon and a file daemon each report their first
  fault only (Go: the first panic is the report). A test reports the `--max-heap` cap once, as its
  first over-memory fault, whichever task tripped it. A fault no test owns gets its own row, named by
  its source: `(file daemon)` for one during the module's top level (every test is then `not run`).
- A deadlock errors that test only. Its report lists the file's blocked daemons, and they keep
  running. As in `chezzi run`, no
  `defer` runs: not the test body's, not a daemon's, not a job's (Go's `fatal error`; the rule is in
  [04-cancel.md](04-cancel.md#6e-stdcancel--cooperative-cancellation--timeouts)).

### `Executor`: a work queue in `std.concurrency.executor`

Use a pool when a daemon per job is too loose: a result (`Task.get()`), a cap on the jobs running at
once, or a `shutdown()` that waits. `Executor` is plain Chezzi in `std/concurrency/executor.chz`,
built on daemons and channels — the VM keeps no Executor type. Import it from its module; it is not a
member of `std.concurrency`:

```chezzi
import std.cancel
import Executor from std.concurrency.executor

fn work(_: cancel.Token) -> int {
    return 7
}

fn main() {
    ex := Executor.new(4)                  # four worker daemons
    defer ex.shutdown()                    # the pool's lifetime is a scope YOU pick
    t := ex.submit(work)                   # queued; the Task comes back at once
    match t.get() {
        ?v: print(v)
        !e: print("job failed: {e.error()}")
    }
}
```

| Member | Behaviour |
|--------|-----------|
| `Executor.new(n)` | Start `n` worker daemons and return the pool. `n` is required; `n < 1` faults `Executor.new(n) needs n >= 1`. |
| `submit(f)` | Queue `f` and return its `Task[T]` at once. Never blocks: the queue is an unbounded channel. `f` is `fn(cancel.Token) -> T`; write `fn(_): …` for a job that ignores the token. On a shut-down pool the returned Task is already settled with the refusal below, so `submit` never faults. |
| `shutdown()` | Stop accepting work, close the queue, and wait for all `n` workers. Already-queued jobs run to their end. Idempotent and safe from several tasks. Raises no job fault. Do not call it from a job of the pool it belongs to: it would wait for its own worker. |
| `cancel()` | Stop accepting work, drop every queued job (its `get()` is `!TaskCancelled`), trip every running job's token, and return without waiting. Call `shutdown()` after it to join the workers. |
| `Task.get()` | Block until the job returns, faults, or is cancelled, then return `?value` or `!e`. Idempotent: every call reads the same outcome, and the outcome is cached in the handle. |
| `Task.done()` | True once the job has finished, faulted, been cancelled or been refused. Never blocks, and never reads false after true. |
| `Task.cancel()` | A queued job is dropped at once and `get()` gives `!TaskCancelled`; a running job's token is tripped and the job decides when to return; an ended job keeps its outcome. Never blocks. |

- **Nothing waits for a pool you never shut down** (Go's exit rule, above). At `main`'s end the
  pool's workers are daemons: they are killed where they are, queued jobs never run and a running
  job's `defer`s do not run. The idiom is `defer ex.shutdown()`.
- **Under `chezzi test`, a test's pool is the test's daemon group.** A test that never shuts its pool
  down still passes: the pool's workers are cancelled at the test's end (their `defer`s run), so its
  jobs cannot reach the next test. With `defer ex.shutdown()` the test waits for every submitted job.
- **A job is a fiber, not a thread.** A worker is a daemon like any `spawn`; a job blocking on a
  `Channel`, a box guard, a sleep, a socket op or a nursery join parks and holds no thread. `n` bounds
  the jobs running at once; a job over the cap waits in the queue.
- **A job's captures are shared** (M3.4, Go): the job holds the submitter's captured values by handle,
  so its writes land on them and it sees the submitter's later writes. Order the two with a `Channel`,
  a box or `shutdown()`, or they race.
- **Reach for `parallel` first.** A pool is for work that must outlive the block that starts it, and
  it does not restart a job (no supervision policies).

#### Faults and `Task.get()`

- **A job's fault or cancel appears only in `t.get()`.** The worker calls the job under `recover` and
  puts the outcome in the Task: `shutdown()` raises nothing, the run does not end, and every sibling
  still runs. `get()` returns the job's own `!e` (its `error()` and `origin()`).
- **`get()` does not flatten.** A job that returns `U!` gives `t.get() -> U!!`: the outer `!` is the
  job's fault or cancel, the inner the value's own. Write `t.get()??` or match twice (Rust's
  `JoinHandle` (the job's own error nests inside the join error)).
- **A refused submit is a Task too.** After `shutdown()` or `cancel()`, `submit` returns an
  already-settled Task whose `get()` is
  `!"submit on a shut-down Executor (it no longer accepts work)"`.
- **A cancelled queued task is `!TaskCancelled`** (`error()` = `task cancelled`). It is a returned
  error, never a fault of the caller.
- **An unused `Task` warns** like a discarded `T!`: bind it (`t := …`) or discard it (`_ := …`).
- **A hard abort is never a Task outcome.** `--max-heap`, `--timeout`, `os.exit` and a deadlock end
  the run; the Task stays unsettled. Under `chezzi test`, a job's `--max-heap` abort is reported as
  the daemon's fault on the test's row (one over-memory row, not one per job).

#### Cancelling a pool

- **A running job is never cut.** `t.cancel()` on a running job trips the token it was given; the job
  decides when to return (poll `tok.cancelled()`, or pass the token to a wait). A job that ignores its
  token still finishes.
- **A queued job is dropped at once** and its `get()` is `!TaskCancelled`.
- **`ex.cancel()`** drops every queued job, stops accepting work, trips every running job's token, and
  returns without waiting. Call `shutdown()` after it to wait for the workers.
- This is the same `std.cancel.Token` as the rest of the concurrency surface
  ([§6e](04-cancel.md#6e-stdcancel--cooperative-cancellation--timeouts)).

#### Blocking inside a job, and the deadlock

A job is a task like a `spawn`ed one: on an empty `recv`, a full `send`, a `wait` or a join it parks.
The deadlock check is one global rule over every task of the run (main, every spawned task, every job),
Go's `all goroutines are asleep`. A one-worker pool whose job `get()`s another job of the same pool is
the shape to know:

```chezzi
import Executor from std.concurrency.executor

ex := Executor.new(1)
outer := ex.submit(fn(_) -> int! {
    inner := ex.submit(fn(_): 1)
    return inner.get() })
outer.get()      # deadlock: every task is blocked, rc=1; the listing names main and the outer job
```

A PARTIAL deadlock (a subset stuck while the rest runs on) is not reported: it hangs, as in Go.
Residuals are in [`backlog.md`](../../contributing/backlog.md).
