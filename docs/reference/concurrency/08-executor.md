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
- **At the main task's end, the `Executor` joins run first, then daemons die**, so a job can still
  use a daemon while the exit waits for the job.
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
  does not cut it: `after_each` and its `Executor` jobs still run to their end.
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
  or a job's fault reads as its own message plus its frames. A daemon, a file daemon and an
  `Executor` job each report their first fault only (Go: the first panic is the report). A test
  reports the `--max-heap` cap once, as its first over-memory fault, whichever task tripped it. A fault
  no test owns gets its own row, named by its source: `(file daemon)` for one during the module's
  top level (every test is then `not run`), `(executor job)` for a module-level job's at the end.
- A deadlock errors that test only. Its report lists the file's blocked daemons, and they keep
  running. It also ends every blocked `Executor` job, a module-level one too. As in `chezzi run`, no
  `defer` runs: not the test body's, not a daemon's, not a job's (Go's `fatal error`; the rule is in
  [05-cancel.md](05-cancel.md#6e-stdcancel--cooperative-cancellation--timeouts)).

### `Executor`: a separately-owned work queue

Use an **explicitly-owned `Executor`** when background work needs more than a daemon gives: a result
(`Task.get`), a cap on running jobs, a `shutdown()` that waits, or a program exit that waits. It is a
long-lived task pool / work queue you create, submit detached work to, and reap yourself (Java's
"separate executor", Elixir's `Task.Supervisor`).

```chezzi
import Executor from std.concurrency   # Executor (like Shared/RwShared/Atomic) is not a global builtin

fn main():
    ex := Executor()                  # a long-lived, explicitly-owned task pool
    defer ex.shutdown()               # lifetime tied to a scope YOU pick — graceful reap on every exit path

    ex.submit(fn(): logger(ch))       # detached, side-effect-only; does NOT join any parallel: dedent

    parallel:                         # structured work runs and joins as normal...
        spawn worker(1, ch)
        spawn worker(2, ch)
    # inner nursery joined here; the submitted logger is still running

    handle_requests()
# ex.shutdown() runs here (via defer): the executor is reaped deterministically
```

| Method | Behaviour |
|--------|-----------|
| `submit(f)` | **start** a detached job at once and return its `Task[T]` ([§5b](02-channel.md#5b-stdconcurrencytask--result-handles-for-executor-work)) without waiting for it. A refused submit (after its own `shutdown()`/`cancel()`, or after the job that CREATED the executor was cancelled) returns an already-settled Task whose `get()` is the refusal text (`submit on a shut-down Executor (it no longer accepts work)`, `submit on an Executor whose creating job was cancelled`) |
| `shutdown()` | **graceful** — stop accepting new work, then **wait** for the submitted work. It raises no job fault: a job fault is its Task's `get()` outcome ([Faults and the drain contract](#faults-and-the-drain-contract)) |
| `cancel()` | **attempt to stop** — drop work that has not started and ask running jobs to stop at their next cancellation point, and return at once (Java `shutdownNow`); call `shutdown()` after it to wait for the cut jobs. **Cooperative, not pre-emptive:** a job with no cancellation point (a bare CPU loop with no back-edge, a syscall already in the kernel) still finishes. A job **sleeping, waiting a timer, or parked in a nested `Executor` join IS ended**, and so is a task of a nursery the job opened that is parked on a channel or in a socket `accept`/`read`/`write`/`connect`. It reaches jobs of a NESTED executor too |

- **`defer` is the lifetime knob.** Bind the owner's reaping to any scope with `defer ex.shutdown()` (a
  function, a `recover:` block, the module top level); `defer`'s all-exit-paths guarantee reaps it on
  fall-through, `?`, `break`/`continue`, return, or panic.
- **A job has an owner.** Unlike a daemon, it has a definite reap point.
  A job holds its captures by handle, as a `spawn` does ([§7](07-sendability.md#7-what-crosses-a-task-boundary)).
- **Submitted work is unstructured *by design*.** Reach for `parallel:` first; use a daemon or an
  `Executor` only when a task must outlive the block that starts it. An `Executor` runs tasks and reaps them; it does
  not restart them (no supervision policies).
- **Usage shape that keeps you out of a race: read or assert after `shutdown()`, never between it and
  the `submit`** — in that window the job is already running.

### How an `Executor` runs jobs

`submit` **starts the job immediately** and `shutdown()` **waits** for the submitted work — the
`ThreadPoolExecutor` / `ExecutorService` model.

- **A job is a spawned task.** It starts the way `spawn` does, reads and writes the run's globals,
  inherits its creator's cancel chain, and parks like any fiber. **Captures are shared** (M3.4, Go): the
  job holds the submitter's captured values by handle, so its write lands on them and it sees the
  submitter's later writes; order the two with a `Channel`, a box or `shutdown()`, or they race.
- **The pool** is the run's own workers: a job runs on the same worker threads as every other task
  (Go: one set of Ms), so an Executor starts no thread of its own and an idle one holds none.
- **`Executor(n)` caps the jobs running at once at `n`** (`Executor()` has no cap; `n < 1` faults
  `Executor(n) needs n >= 1`). A job over the cap is held: it starts when a running job finishes, and a
  parked job still counts as running (CPython `ThreadPoolExecutor(n)`). `n` jobs that each wait for a
  held job are a deadlock: every task is blocked, and the report lists each started job at its
  blocking op (a job held behind the cap never started, so it is not listed; CPython hangs there).
- **A blocked job parks.** A job blocking on a `Channel`, a `Shared`/`RwShared` guard,
  `time.sleep_ms`/a timer wait, a socket op, a nested `Executor`'s `shutdown()` join or a nursery join
  parks like any fiber and holds no thread, so `CHEZZI_THREADS=1` still runs one CPU runner.
- **A submit that returned without a fault and is under the cap always starts**, unless a run halt (an
  exit, a deadlock) drops it. `cancel()` marks the Executor shut before it
  trips the cancel, so a `submit` racing a job's `cancel()` either faults or starts its job.
  `cancel()` cancels held jobs only; a started job runs to its first cancellation point.
- **A run end keeps what was printed.** A job that calls `os.exit` ends the run, and so does
  a task at any depth of a job's `parallel:` blocks, or a job of an Executor that a job joins, that calls `os.exit`. What it
  printed before that reaches stdout, and so does the output of every job that finished, wherever
  `main` is when the run ends: at a `recv`, in a join, or in the exit drain (Go: a goroutine's writes
  before `os.Exit` are on stdout). An `os.exit` still runs no `defer` in any party.

#### Job states

A job is held, running (or parked), or ended. Before it releases a held job, the runtime reads the run
halt and the Executor's cancel (its own `cancel` flag or its creator's):

1. after an `os.exit`: drop every held job and settle no Task. No `defer` runs after an exit and no
   reader returns, so nothing runs or prints after it (CPython `os._exit`, Go `os.Exit`).
2. under a cancel (`ex.cancel()`, `t.cancel()` on a held job, or a creator cancel): drop every held
   job and settle each Task it drops or cuts with the error
   `task cancelled: cancel() stopped it before it finished` (CPython `shutdown(cancel_futures=True)`).
3. after the run's deadlock: drop every held job.
4. else: release held jobs while fewer than `n` run.

A job fault does not drop a held job. A started job that returns after a cancel keeps its value, and a
ready `recv` completes after a cancel. Grid: `tests/executor_stop_grid.rs`.

#### Faults and the drain contract

- **A job fault or cancel appears only in `t.get()`.** `get()` returns the value or the `!e` of the
  fault: the job's own error (M3.2), whose `origin()` gives the job's fault site. `shutdown()`, the run end and the end of a test raise no
  ordinary job fault. An unused `Task` gets the discard warning: bind it (`t := …`) or discard it
  (`_ := …`).
- **A job fault costs only its own result.** Its siblings still run (Python's
  `ThreadPoolExecutor`, Java's `ExecutorService`, Go's `errgroup`, none of which abort siblings by
  default). A non-terminating sibling therefore still blocks `shutdown()`.
- **A hard abort is never a Task outcome.** A `--max-heap` abort ends the run, and a `--timeout` cut
  leaves the Task unsettled, though the join still waits for the jobs it cancelled, so their
  `defer`s run before the test ends; `os.exit` and a deadlock are run halts as well. At an `os.exit` or a
  `--max-heap` abort, a nursery join that still waits for its children stops waiting, as in Go:
  nothing runs after the halt. A `defer` still runs whole under a `--max-heap` abort, so a join
  inside it runs its cancelled children itself and completes. A job that re-enters
  its own `Shared`/`RwShared` guard or closes a lock cycle blocks there for good; once every task is
  blocked the run ends with the deadlock report, however main joins it (`t.get()`, `recover:` around
  it, `shutdown()`).

  ```chezzi
  ex := Executor(1)
  bad_t := ex.submit(bad)    # faults: index 5 out of bounds
  slow_t := ex.submit(slow)  # still runs: "sibling ran" is printed
  ex.shutdown()              # no fault here
  match bad_t.get():
      ?_: pass
      !e: print(e.error())   # index 5 out of bounds (len 1)
  ```

- **Want the siblings to stop?** Thread a `std.cancel.Token` through the closures and poll
  `tok.cancelled()` ([§6e](05-cancel.md#6e-stdcancel--cooperative-cancellation--timeouts)) — the
  same split Go uses (`errgroup` + `context`), and the reason there is no abort flag on the Executor.
  For first-fault-aborts-everything semantics, use a `parallel:` nursery.
- **A resource cap is a separate kill switch.** An over-memory/`--timeout` abort trumps run-all,
  because a bound a sibling can outlive is not a bound: it stops the jobs that have not yet reached a
  cancellation point. Under `--timeout` the join waits for the stopped jobs' `defer`s.
- **A dead stdout is NOT such a cap.** A broken pipe raises an ordinary fault in the job that printed,
  and every sibling still runs to completion, matching CPython's `ThreadPoolExecutor`. Under a graceful
  `shutdown()`, a submitted job that never prints and never returns (`while true: j = j + 1`) runs
  forever, so `chezzi run x.chz | head -1` on that program hangs — CPython hangs on the same shape. Use
  `cancel()`: it cancels that job at its loop back-edge (measured 54 ms). A `parallel:` nursery
  aborts siblings on any fault, this one included.

#### Cancelling jobs

- **A job sleeping, waiting a timer, or parked in a NESTED `Executor` join IS ended by
  `cancel()`** (measured: 55 ms against a `time.sleep_ms(3000)`, and the code after the sleep
  never runs; 213 ms against a job parked in an inner `shutdown()` whose own job runs
  `process.run("sleep 6")`). That deadline is ours, so it is a continuous checkpoint
  ([§6e](05-cancel.md#cancellation-points)). This is a **deliberate divergence from CPython**:
  `ThreadPoolExecutor.shutdown(cancel_futures=True)` does not interrupt a running `time.sleep(3)`
  (measured 3001 ms), and Go's `time.Sleep` is uninterruptible too. But Chezzi's `sleep_ms` is a fiber
  wait, and its ancestor is the async sleep both languages DO cancel — `asyncio.sleep` under a
  `TaskGroup` (cancelled at 50 ms), Go's `select { <-time.After; <-ctx.Done() }` (100 ms). An executor
  must not disagree with the nursery beside it.
- **A NESTED executor's jobs are ended too.** An `Executor` created *by a running job* inherits that
  job's cancel flag — keyed on who **created** the executor, never on who calls `submit` (a job of an
  unrelated executor may submit to it without handing over its cancel chain). Measured: an outer job
  creates an inner executor, submits a `sleep_ms(8000)`, then sleeps 8000 itself; `cancel()` at
  50 ms cuts the outer job at 56 ms with no job line printed. The ancestors are split: CPython's nested
  `ThreadPoolExecutor` does not propagate (8.04 s, both lines printed); Go's derived
  `context.WithCancel(parent)` does (50 ms). Chezzi follows its own consistency: one spelling of one
  wait cannot have two cancellation rules.

#### Program exit and `chezzi test`

- **Program-exit join.** An `Executor` is **detached** — it outlives the scope that created it — so an
  executor never explicitly `shutdown`/`cancel`-ed is joined at a clean program exit, in
  creation order: the run waits for its in-flight work. A hard `std.os.exit` skips it (consistent with
  how it skips `defer`); a faulting program is not joined. This holds for an executor created inside a
  task too.
- **Detached from NURSERIES, not from an enclosing executor job.** An `Executor` created inside a
  `parallel:`/`spawn` task is not a child of that nursery: the nursery ending does not end it. An
  `Executor` created inside a running executor job is detached in the same LIFETIME sense — it is
  joined at exit, not at its creating job's return — but it inherits that job's **cancel** flag.
  Lifetime and cancellation are separate axes.
- **Under `chezzi test`, the join is scoped per test.** An executor created inside a `test fn` (or a
  suite method) is joined at the end of THAT test, and a job fault there stays in its Task (`t.get()` errors the test). An executor
  created at a `*_test.chz` module top level or in a suite's `before_all` belongs to no test, so it is
  joined only at the end of the FILE, unattributed and best-effort. A job a test leaks that calls
  `std.os.exit` errors THAT test (the run continues, rc=1), while a job leaked through an executor the
  test did not create is absorbed by whichever later test is running when the exit fires.
  `tests/exit_status.rs` pins both halves.

#### Blocking inside a job, and the deadlock

A job is a task like a `spawn`ed one: on an empty `recv` / full `send` / `wait:` it parks, and main
does the same. A `deadlock` is one global check: every task of the run (main, each `spawn`ed task,
each started job) is asleep, Go's `all goroutines are asleep` rule. So a stuck executor ends the run
at once instead of hanging (two jobs deadlocked in one executor, two executors deadlocked on each
other, a blocked job with main at `shutdown()` or `t.get()`, listed as `waiting for an Executor
join`), while a job whose producer is still running keeps waiting, and `ex.submit(fn(): ch.send(42))`
followed by `ch.recv()` in `main` works (Go and CPython both print the value). A PARTIAL deadlock (a
subset stuck while the rest runs on) is not reported: it hangs, as in Go. Residuals are in
[`gaps.md`](../../contributing/gaps.md).
