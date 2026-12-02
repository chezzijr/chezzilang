## 8. Daemon / background tasks

A `spawn` that is not directly in a `parallel:` block ([§3](01-model.md#nursery-scoping-rules)) is a
**daemon**, as with Go's `go f()`. Nothing waits for it:

```chezzi
import std.time

fn tick():
    defer print("never printed")
    time.sleep_ms(2000)

spawn tick()
time.sleep_ms(50)
print("main ends")      # the only line printed; rc=0
```

- **The main task's end kills a daemon, and its `defer`s do not run** (Go). The main task is the
  entry module's top level, so a `fn main()` that returns while the top level runs on ends nothing.
  A daemon parked at that point is not a deadlock.
- **A daemon's fault ends the run**, as a panicking goroutine ends a Go process.
- **A parent's fault or cancel does not reach a daemon.** A `recover:` that catches the parent's
  fault leaves the daemon running.
- **A deadlock counts daemons.** When every task is blocked, daemons included, the run ends with
  the deadlock report, which lists them.
- **A daemon that returned keeps no memory.** The next daemon reuses its slot, so a server that
  starts daemons forever holds slots only for its peak of live daemons.

#### Daemons under `chezzi test`

- A test's daemons are cancelled at the end of that test and their `defer`s run, so a daemon a test
  leaks cannot reach the next test. Go has no such end. The exception is a deadlock, which runs no
  `defer` (see the last item).
- A daemon from a `*_test.chz` module top level or a suite's `before_all` lives until the end of the
  file, so one server can serve every test.
- A test daemon's fault errors that test only, and the file's daemons keep running. A fault while
  `before_each` runs cuts that hook, so the test body does not run. A fault while `after_each` runs
  does not cut it: `after_each` and the daemons it starts still run to their end.
- A file daemon's fault ends the file: the running test errors and no later test starts. The
  summary counts the tests it stopped: `(2 not run: a file daemon faulted)`, and `--errors=json`
  totals carry `not_run`. A run with such tests fails. A `--fail-fast` stop counts no `not run`. A
  file daemon that has not run when the file ends never faults (Go: a goroutine that never ran
  never panics).
- **Every fault is reported once, on its owner's row.** The first fault of a test sets its verdict.
  Each later one is listed under it as `  also <STATUS> (<file:line:col>) <msg>`, then its frames:
  a daemon's fault that lands after the test failed, an `after_each` that fails after the body did,
  a `defer` that faults while a daemon's fault unwinds the body. The counts stay one per test.
  A phase prefix (`before_each failed:`, `after_each failed:`, `before_all failed:`,
  `after_all failed:`, `suite construction failed:`) names only that hook's own fault; a daemon's
  fault reads as its own message plus its frames. A daemon and a file daemon each report their first
  fault only (Go: the first panic is the report). A test reports the `--max-heap` cap once, as its
  first over-memory fault, whichever task tripped it. A fault no test owns gets its own row, named by
  its source: `(file daemon)` for one during the module's top level (every test is then `not run`).
- A deadlock errors that test only. Its report lists the file's blocked daemons, and they keep
  running. As in `chezzi run`, no
  `defer` runs: not the test body's, not a daemon's, not a job's (Go's `fatal error`; the rule is in
  [05-cancel.md](05-cancel.md#6e-stdcancel--cooperative-cancellation--timeouts)).

### `Executor`: a work queue in `std.concurrency.executor`

Use a pool when a daemon per job is too loose: a result (`Task.get()`), a cap on the jobs running at
once, or a `shutdown()` that waits. `Executor` is plain Chezzi in `std/concurrency/executor.chz`,
built on daemons and channels — the VM keeps no Executor type. Import it from its module; it is not a
member of `std.concurrency`:

```chezzi
import std.cancel
import Executor from std.concurrency.executor

fn work(_: cancel.Token) -> int:
    return 7

fn main():
    ex := Executor.new(4)                  # four worker daemons
    defer ex.shutdown()                    # the pool's lifetime is a scope YOU pick
    t := ex.submit(work)                   # queued; the Task comes back at once
    match t.get():
        ?v: print(v)
        !e: print("job failed: {e.error()}")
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
- **Reach for `parallel:` first.** A pool is for work that must outlive the block that starts it, and
  it does not restart a job (no supervision policies).

#### Faults and `Task.get()`

- **A job's fault or cancel appears only in `t.get()`.** The worker calls the job under `recover:` and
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
  ([§6e](05-cancel.md#6e-stdcancel--cooperative-cancellation--timeouts)).

#### Blocking inside a job, and the deadlock

A job is a task like a `spawn`ed one: on an empty `recv`, a full `send`, a `wait:` or a join it parks.
The deadlock check is one global rule over every task of the run (main, every spawned task, every job),
Go's `all goroutines are asleep`. A one-worker pool whose job `get()`s another job of the same pool is
the shape to know:

```chezzi
ex := Executor.new(1)
outer := ex.submit(fn(_):
    inner := ex.submit(fn(_): 1)
    return inner.get())
outer.get()      # deadlock: every task is blocked, rc=1; the listing names both jobs
```

A PARTIAL deadlock (a subset stuck while the rest runs on) is not reported: it hangs, as in Go.
Residuals are in [`gaps.md`](../../contributing/gaps.md).
