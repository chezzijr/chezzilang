## Blocking-context table

A task that waits lets the other tasks run, at every `--threads` count. The table says how each operation waits:

| wait | in a task | in a host callback |
|---|---|---|
| `recv`, a full `send`, `wait` (with or without a timer or send arm), `timer(ms).recv()`, `time.sleep_ms` | parks | blocks a thread |
| a `Shared` or `RwShared` guard, the end of a `parallel`, `shutdown()` of a pool | parks | blocks a thread |
| `accept`/`read`/`write`/`recv_from` on a socket, the handshake of `net.connect`, `std.request`, `std.process`, a read or write on a child's pipe, `Child.wait_child()`, `ffi.wait_readable`, `ffi.wait_writable` | parks | blocks a thread |
| `fs.*`, `io.*` on a whole file | parks | blocks a thread |
| a read of stdin; a `File` on a FIFO, a pipe or a device | blocks a thread | blocks a thread |
| an `extern` C call | blocks its thread | blocks its thread |

- **Parks**: the task holds no thread. **Blocks a thread**: another thread runs the other tasks.
- **In a task** means `main`, a spawned task or a pool job. It includes every callback and hook that such a task runs (an
  operator, `str`, `==`, a sort, `map`, a generator, a `json.decode` default, a box closure, a `defer`), except the next
  ones.
- **A host callback** is a C library that calls Chezzi code (FFI), a `hash` or `eq` that a map or set operation calls, or a
  `defer` inside one of these.
- **A C call** gives its place to another task when it lasts longer than about 20 µs to 10 ms, also at `--threads=1`. A
  cancel, a fault or `os.exit` reaches the task when the call returns. With `CHEZZI_SCHED_SEED`, a replay is exact only
  for C calls shorter than 20 µs.
- An operation on a regular file through a `File` handle is short, so it does not let another task in.

**Which waits count as a deadlock.** The run ends with `deadlock: every task is blocked` when no task is awake
([02-channel.md](02-channel.md)).

| the task waits | it is |
|---|---|
| on a channel, a `wait`, a guard or the end of a `parallel` | asleep |
| on a timer that has not fired: `sleep_ms`, a `wait` with a timer arm | awake |
| on stdin, a file, a socket, a child process or a C call | awake |
| on a `signal.notify` channel | awake |
| on anything, in a host callback | awake |

So a wait in a host callback that nothing can end **hangs** the run with no report. Go reports a deadlock where Go code waits
in the same way.

---

### Sockets and the pipes of a child — where a would-block op blocks

An operation on a socket, or on the `stdin()`, `stdout()` or `stderr()` of a `process.Child`, parks the task.

- **Any number of tasks may wait on one handle.** Two tasks in `accept()` on one listener get one connection each, and one
  task may read a socket while another writes to it.
- **One task at a time should write to a socket or a pipe.** A big write goes in blocks, and the blocks of two writers may
  mix. Go holds a lock for the whole write.
- **One task at a time should read text from a socket** (`read`), or lines from any stream. With two readers, one may get
  a part of a character, or wait although there is text. `read_bytes` is safe.
- **A cancel, a fault of a sibling, or `chezzi test --timeout` ends each such wait.**
- **A `close()` from another task ends every operation that waits on the handle**, with the error `<op> on a closed
  listener` or `<op> on a closed socket`. It also ends a read or write that waits on a `File`, with the error of a closed
  file. Of a child's pipes only `stdin()` has a `close()`.
- **At top level, an operation with no limit can wait forever**, as in Go: nothing cancels `main`, and `chezzi run` has no
  `--timeout` (`chezzi run: unknown flag '--timeout=500'`). Set a limit with `sock.set_timeout(?ms)` or `accept(?ms)`, put
  the call in a token's [`run`](04-cancel.md#run-a-limit-on-a-wait), or let a task that waits on
  `signal.notify([signal.INT])` close the socket. SIGINT ends the program.
- **A task that waits on a socket is awake**, so while it waits no deadlock is reported, also when all other tasks are stuck.

**Stdin, FIFOs, pipes and devices.** An open, read, write, flush or close that waits lets the other tasks run, also at
`--threads=1`, so the task at the other end of a FIFO can go on. A `print` or `str` of a `File` that another task is using
waits in the same way.

---

### 6g. Checking your own program for schedule-dependence

Run the program at two worker counts and compare. `CHEZZI_THREADS=1` runs one task at a time:

```sh
CHEZZI_THREADS=1 chezzi run prog.chz > a.txt
CHEZZI_THREADS=4 chezzi run prog.chz > b.txt
diff a.txt b.txt
```

A difference can be a race, or only the print order of two tasks, which is not fixed ([Output
ordering](01-model.md#output-ordering-streaming-cli-vs-buffered-sink)). Compare the set of lines, or give the program a
fixed order, before you call it a bug. To repeat one schedule, use `CHEZZI_SCHED_SEED`
([`dev-commands.md`](../../contributing/dev-commands.md)).

## 7. What crosses a task boundary

**A task shares the parent's values, as in Go. Nothing is copied.** This holds for a captured local, an argument of
`spawn f(xs)`, the receiver of `spawn obj.m()`, the captures of a pool job, a value sent on a `Channel`, stored in a box or
returned through a `Task`. A module global is one variable for the whole run. A loop variable is a new variable in each step.

> Put every write that another task reads in an order: with a join, a `Channel` or a box (`Shared[T]`, `RwShared[T]`).
> Without one, the two tasks race, and a race is a bug of the program.

```chezzi
fn fill(m: Map[int, int], done: Channel[int]) {
    m[2] = 2
    done.send(1)
}

xs: Map[int, int] = {}
n := 0
done := Channel[int](1)
parallel {
    spawn {
        _ := done.recv()     # the channel puts the two writes to xs in order
        xs[1] = 1
        n = 5
    }
    spawn fill(xs, done)
}
print(xs.len(), n)           # 2 5
```

### Every value crosses

Every value can cross. A copy of a `Channel`, a box, a `File`, a `Socket`, a `Listener`, a `UdpSocket`, a `Child`, an
`Executor` or a `Task` is still the same channel, box, file, socket, process or pool. A **module** is not a value: `spawn
take(math)` is the error `module 'math' is not a value`, as `take(math)` is.

### Writes from a task

The parent sees every write of a task after the join: a new value for a captured local, a `push` on a captured list, a
field of the receiver, a change that a callee makes to its argument.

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

A race is memory-safe ([data races](01-model.md#data-races)): you can get a wrong value, a missed map hit or an
out-of-range fault, never a crash of the VM. No check finds a race, at compile time or at run time.

### Generators

A generator is shared too: after the join, the parent's `next()` goes on where the task stopped. If a task calls `next()`
while another task runs the body, it faults with `generator already running`, and `recover` catches it.

## 8. Daemon / background tasks

A `spawn` that is not directly in a `parallel` block ([§3](01-model.md#nursery-scoping-rules)) is a **daemon**. Nothing waits
for it, as with Go's `go f()`:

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

- **The end of the main task kills every daemon, and their `defer`s do not run.** The main task is the top level of the
  entry file, so the return of a `fn main()` ends nothing while the top level goes on. A daemon that waits at that moment
  is not a deadlock.
- **A fault of a daemon ends the run.**
- **A fault or cancel of the parent does not reach a daemon.** If a `recover` catches the parent's fault, the daemon goes on.
- **A deadlock counts daemons.** When every task is blocked, daemons included, the report lists them too.
- A daemon that returned keeps no memory, so a server can start daemons forever.

#### Daemons under `chezzi test`

| daemon started in | lives until | its fault |
|---|---|---|
| a test, also a nested one | the end of the innermost test around it; then it is cancelled and its `defer`s run | errors that test only; the test around it goes on |
| the top level of a `*_test.chz` file | the end of the file, so one server can serve every test | errors the running test, and no later test starts |

- A daemon's fault cuts the test body, but not a `cleanup`: the cleanup, and the daemons it starts, run to their end.
- **After a fault of a file daemon** the summary counts the tests that did not start, `(2 not run: a file daemon
  faulted)`, and `--errors=json` has `not_run` in its totals. The run fails. A `--fail-fast` stop does not count here. A
  file daemon that has not run when the file ends never faults.
- **The first fault of a test is its verdict.** Each later one is listed under it as `  also <STATUS> (<file:line:col>)
  <msg>`, with its frames, and the test still counts once: a daemon's fault after the test failed, a `cleanup` that fails
  after the body, a `defer` that faults while a daemon's fault ends the body.
  - Only a fault of the cleanup itself has the prefix `cleanup failed:`.
  - A daemon reports its first fault only. When the daemons of a test end together, the first of their faults is reported.
  - **A fault in a `defer` that runs because the test ended fails the test**, as in a cancelled `parallel` child.
  - A test reports the `--max-heap` limit once, whichever task went over it.
  - A fault that belongs to no test has its own row, such as `(file daemon)` for one during the top level; every test is then
    `not run`.
- **A deadlock errors that test only**, and no `defer` runs, in the body, a daemon or a job. The report also lists the
  blocked daemons of the file, and they go on ([04-cancel.md](04-cancel.md#the-deadlock-report)).

### `Executor`: a work queue in `std.concurrency.executor`

Use `parallel` first. Use a pool when the work must outlive the block that starts it, or when you want the result of each job
(`Task.get()`), a limit on the jobs that run at once, or a `shutdown()` that waits.

```chezzi
import std.cancel
import Executor from std.concurrency.executor

fn work(_: cancel.Token) -> int {
    return 7
}

fn main() {
    ex := Executor.new(4)                  # four workers
    defer ex.shutdown()
    t := ex.submit(work)                   # returns at once
    match t.get() {
        ?v: print(v)
        !e: print("job failed: {e.error()}")
    }
}

main()
```

| Member | Behaviour |
|--------|-----------|
| `Executor.new(n)` | starts `n` workers. `n` is required; `n < 1` faults `Executor.new(n) needs n >= 1` |
| `submit(f)` | queues `f: fn(cancel.Token) -> T` and returns its `Task[T]`. Never blocks and never faults: the queue has no limit. Write `fn(_): …` for a job that ignores the token |
| `shutdown()` | takes no more jobs, runs the queued ones to their end, and waits for the workers. Call it any number of times, from any task, but not from a job of the same pool: that job would wait for itself. Raises no fault of a job |
| `cancel()` | takes no more jobs, drops the queued ones and trips the token of each running one. Does not wait: call `shutdown()` after it |
| `Task.get()` | waits for the job, then returns `?value` or `!e`; the same answer on every call |
| `Task.done()` | true once the job has ended, faulted, been cancelled or been refused. Never blocks |
| `Task.cancel()` | drops a queued job, or trips the token of a running one; an ended job keeps its result. Never blocks |

- **Nothing waits for a pool that you do not shut down.** Its workers are daemons: at the end of `main`, queued jobs never
  run, and running jobs stop without their `defer`s. So write `defer ex.shutdown()`.
- **Under `chezzi test`**, the end of the test cancels the workers of its pools and runs their `defer`s. With `defer
  ex.shutdown()` the test waits for every job.
- **A job is a task**: a wait in it parks and holds no thread. It still counts as one of the `n` running jobs.
- **A job shares its captures** ([§7](#7-what-crosses-a-task-boundary)). Put its writes and yours in an order, with a
  `Channel`, a box or `shutdown()`.
- A pool does not restart a job that failed.

#### Faults and `Task.get()`

- **A fault or cancel of a job appears only in `t.get()`**, as the job's own `!e` with its `error()` and `origin()`. The
  run and the other jobs go on.
- **`get()` does not flatten.** For a job that returns `U!`, `t.get()` is a `U!!`: the outer error is a fault or cancel of
  the job, the inner one is the job's own. Write `t.get()??` or match twice.
- **After `shutdown()` or `cancel()`**, `submit` returns a finished Task. Its `get()` is
  `!"submit on a shut-down Executor (it no longer accepts work)"`.
- **A queued job that was cancelled** gives `!TaskCancelled`; its `error()` is `task cancelled`.
- **A Task that you do not use is a warning**, as for a dropped `T!`. Bind it (`t := …`) or drop it (`_ := …`).
- **`--max-heap`, `--timeout`, `os.exit` and a deadlock** end the run, not the Task: `get()` never returns. In `chezzi
  test`, a `--max-heap` stop in a job is reported once, as a fault of the worker.

#### Cancelling a pool

A running job is never cut. A cancel only trips the token that the job got, and the job decides when to return: poll
`tok.cancelled()`, or put a wait in `tok.run(f)`. A job that ignores its token runs to its end. It is the token of
[`std.cancel`](04-cancel.md#6e-stdcancel--cooperative-cancellation--timeouts).

#### Blocking inside a job, and the deadlock

A job that waits for another job of the same pool needs a free worker. With one worker there is none:

```chezzi
import Executor from std.concurrency.executor

ex := Executor.new(1)
outer := ex.submit(fn(_) -> int! {
    inner := ex.submit(fn(_): 1)
    return inner.get()
})
_ := outer.get()      # deadlock: every task is blocked; the list names main and the outer job
```

If any other task still runs, the stuck jobs are not reported: the run hangs, as in Go.
