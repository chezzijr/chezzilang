## 6e. `std.cancel` — cooperative cancellation & timeouts

A `Token` says "stop". You pass it down a call tree, and `cancel()` or a deadline ends every task that uses it.

```chezzi
import std.cancel

c := cancel.manual()             # ends when you call c.cancel()
t := cancel.timeout(500)         # ends after 500 ms, or at t.cancel()
child := c.derive()              # ends when c does; child.cancel() does not touch c
```

| Method | Returns | Meaning |
|--------|---------|-------|
| `run(f)` | `T!` | runs `f: fn() -> T!`; `!"timeout"` or `!"cancelled"` once the token is done |
| `cancelled()` | `bool` | is this token, or an ancestor, done? Never waits |
| `reason()` | `str?` | `"cancelled"`, `"timeout"`, or `None` while the token is live |
| `done()` | `Channel[()]` | gives `()` once the token is done, for a `wait` arm; the same channel on every call |
| `cancel()` | `None` | ends the token and all its descendants; from any task, any number of times |
| `derive()` | `Token` | a child token, also `cancel.derive(parent)` |
| `deadline_at()` | `float` | absolute monotonic seconds, `0.0` if there is no deadline |

### `run`: a limit on a wait

No I/O function takes a token. Put the call in `run`:

```chezzi
import std.cancel
import std.request

match cancel.timeout(300).run(fn(): request.get("http://127.0.0.1:8080/")) {
    ?r: print(r.status)
    !e: print(e.error())        # "timeout" after 300 ms, or the error of the call itself
}
```

- `f` runs in its own task and ends at its next [cancellation point](#cancellation-points). Its `defer`s have run when
  `run` returns.
- A read of stdin, `fs.*`, `io.*` on a whole file and a C call are not cut: `run` returns after they do.
- A token that is done already does not start `f`.
- `f` returns a `T!`, so a function that cannot fail returns `?x`.
- A fault in `f` is a fault of `run`, and a `recover` around it catches it.
- One `run` costs about 0.2 ms. Put it around a call or a whole job, not inside a hot loop.

### Ask the token yourself

Outside `run`, a token only signals. Poll it in a CPU loop, and race `done()` in a loop over a channel:

```chezzi fragment
fn crunch(tok: Token, out: Shared[int]) {
    for i in 0..100000000 {
        if tok.cancelled() { return }     # an ordinary return: defers run
    }
    out.set(1)
}

fn serve(tok: Token, io: Channel[str]) -> !RecvError {
    wait {
        r := io.recv(): handle(r?)
        _ := tok.done().recv(): cleanup()
    }
}
```

A loop that polls a timeout stops on time in every run, because the poll reads the clock. Where a manual cancel stops a CPU
task that does not poll depends on timing.

### Parents and children

- A cancel or a timeout of a parent reaches every descendant, and wakes a task that waits on a descendant's `done()`.
- The link holds across tasks: a token in a spawned task or from a channel is the same token, and a child derived there has the
  same parent.
- A child has the soonest deadline of itself and its ancestors. A child of a timed-out token is done at once, with
  `"timeout"`.
- The nearest cause wins, and the first one stays: `cancel()` after the deadline still gives `"timeout"`.
- A task that `done()` wakes always reads `cancelled() == true`.
- A live parent keeps every child it derived until it is cancelled or dropped, so do not derive many short-lived children from
  one long-lived token.
- `derive()` takes constant time. `cancelled()` gets slower with depth: 0.3 µs for a root, 1.7 µs at depth 5, 178 µs at depth
  100, 2.4 ms at depth 400. In Go this check does not depend on the depth.

---

### Cancellation points

A cancel comes from a token's `run`, from the fault of a sibling task, or from a `parallel` block that is left early. It ends a
task only at one of these points:

- **the end of a loop step**;
- **a call that is about to wait** (table below);
- **the `}` of a `parallel` block**, and the end of a test that has daemons. The code after the block does not run. This point
  reads a cancel from outside the block, not a fault of the block's own tasks.

| wait | a cancel during it |
|---|---|
| `time.sleep_ms`, `time.timer(ms).recv()`, `ch.recv()`, a `send` on a full channel, `wait`, a guard of a `Shared` | ends it at once |
| a socket operation, a read or write on a child's pipe, `Child.wait_child()`, `ffi.wait_readable`, `ffi.wait_writable` | ends it at once (within 5 ms inside an FFI callback or a `hash`/`eq` of a map lookup); a child of `spawn_child` lives on |
| `std.request` | ends it at once and closes the connection; a name lookup or a connect goes on in the background until its own limit |
| `process.run`, `run_args`, `cmd`, `run_bytes`, `run_args_bytes`, `call` | kills the child and ends the call; a process that the child started lives on |
| `fs.*`, `io.*` on a whole file, a read of stdin, a C call | seen after it returns; the value it returns is dropped |

This is the same in `main`, in a task and in a pool job. What is not a point:

- **A call that does not have to wait**: a `send` with room, a `recv` with a value ready, a ready `wait` arm, an `else`, a
  `try_*`, a free guard. The task ends at its next point. At a `recv` or a `wait`, a value, a done token and a fired timer win over the
  cancel.
- **A function call.** So a recursion with no loop runs to its end (as in Go and Python), a function that returned keeps its result, and
  a task always runs the straight-line code at its start, with the `defer`s there.
- **An operator or a protocol hook** (`+`, `<`, `==`, `[]`, `in`, `hash`, `str`, `iter`) and a generator's `next()`. A loop inside the
  hook has its own points.
- **A container operation that calls a hook for each element**: a sort by `compare`, `xs == ys`, building a `Map`, `str` of a list.
  A method that takes your function is different: `map`, `filter`, `fold`, `sort_by`, `sort_by_key` and the box methods have one point per element.
- **Anything in a `defer`** ([below](#defer-under-cancellation)).

A task that waited for a guard looks for a cancel before it takes the guard, so it does not take one that the cancel freed.

`os.exit` and a deadlock end the whole run. They also stop a task at its next function call, so they stop a recursion too. A child process that still runs goes on, as in Go.

### A fault in a `parallel` block

- A child's fault ends the block's owner at its next point, in `main`, a function, a task or a pool job, also when it waits at an inner
  `parallel`. A CPU loop of the owner may run up to 1,024 more steps. A `recover` outside the block catches the fault,
  also when the owner is inside another `recover` in the block; that one does not catch it.
- The siblings are cancelled, and so are all the `parallel` blocks inside them. A fault of an inner block does not cancel a sibling of
  its owner.
- A pool made outside the block is not cancelled. A cancelled owner stops waiting in `shutdown()`, and the workers live until the scope
  that made the pool ends (`main`, or the test).
- How far a sibling got, and so which lines it printed, can differ from run to run.

---

### `--timeout` and `--max-heap`

Both are flags of `chezzi test`. No `recover` catches them.

- **`--timeout` ends every wait in the table above that a cancel ends at once**: at top level, in a task, in a job and in a callback. A limit of the
  operation itself is an ordinary `!"timeout"`, and the flag does not change it.
- **`--max-heap` counts the whole run.** Three tasks that hold 4.2 MB each are over a 10 MB cap together. The values that a
  queued or running pool job holds count too.
- When any task goes over the cap, sleeping and waiting tasks stop at once. The others stop at their next loop step, wait or function call, and after an operation that
  takes something from another task (a channel, a box, a socket). A loop that reads a plain shared value may still end and run the next line.
- The `defer`s of the task that went over the cap run. They may send, close or set a box, but the task that this wakes stops there: only its
  own `defer`s run, and a `defer` it is inside finishes.
- A `defer` that allocates so much that the garbage collector runs while the heap is over the cap is cut.
- The verdict is `OVER-MEMORY`. A `defer` that waits for a stopped task never ends, and the report lists that deadlock on an `also`
  line.

---

### `defer` under cancellation

**A cancelled task runs all its `defer`s**, last one first. It first cancels its own `parallel` blocks and waits for their tasks.

- **A cancel never cuts a `defer`.** Loops, waits and callbacks in it run to their end, so a `defer` that sleeps 10 s delays the end of the
  `parallel` block by 10 s. A `spawn` or `parallel` in it is not cancelled either, except by a fault in that block.
- **Every spawned task starts**, also when a sibling has faulted already. It runs to its first point, so its `defer`s there run.
- **A `recover` in a `defer` catches a fault of that `defer`**, and the rest of the cleanup runs. The task still ends. A `recover`
  outside the `defer` does not stop a cancel.
- **A fault in a `defer` of a cancelled task is reported**: the `parallel` block raises it, or `Task.get()` gives it for a pool job.
  Any ordinary fault is reported before it, so the first cause wins. The same holds for an owner that its child's fault ended.
- When a task's own fault runs the `defer`, the newer fault replaces the older one, as in Go.

**What does cut a `defer`:**

| event | `defer`s |
|---|---|
| `os.exit` | none run in any task, and a running one is cut. Printed text is written out. An `os.exit` inside a `defer` works and sets the exit code, also after a sibling's fault |
| a deadlock | none run in any task (as in Go) |
| `--timeout` | they run, but each wait in them ends at the deadline, so that `defer` does not finish. The report is the timeout |
| `--max-heap` | they run, and a wait in them waits |

- `--timeout` or `--max-heap` in a `defer` replaces the fault that the `defer` runs under, also inside a `recover` block. A fault in a
  `defer` before the deadline is an ordinary one.
- `--timeout` also cancels the test's daemons and pool workers and waits for them, so their `defer`s run before the next test. A job
  in a file or C call delays it.

**A cleanup that waits for something that never comes** is a [deadlock](#the-deadlock-report) once every other task is blocked too. The
report then replaces the fault or cancel that started the cleanup. An `os.exit` from another task wins over it. While another task runs, or the cleanup waits on a
socket, the program hangs, as in Go.

### Which fault is reported

1. `os.exit`;
2. the run's own cause: `--timeout`, `--max-heap`, a fault, a deadlock.

- A child's fault prints the frames of the task that faulted, not of the block's owner.
- A pool job's fault is only in its `Task.get()`. A `--max-heap` stop in a job is reported once, as the fault of its worker.

### The deadlock report

When every task is blocked, the run ends and lists each task at its wait, as Go's `all goroutines are asleep`. No `recover` catches it, no
`defer` runs, and the report is the same at every worker count.

```
deadlock: every task is blocked
  task 1: waiting for a nursery join at g.chz:12:1
  task 2: recv() on an empty channel at g.chz:5:10
    at take (called at g.chz:14:45)
    at <closure> (called at g.chz:14:13)
    at <spawned task> (called at g.chz:13:9)
  task 3: waiting for the Shared guard at g.chz:17:13
    at <spawned task> (called at g.chz:15:9)
```

- `main` is task 1, and a task comes before the tasks it spawned. The position of the error is the wait of task 1.
- The waits: `recv() on an empty channel`, `send() on a full channel`, `send() on a rendezvous channel`, `wait: on channels that are
  all empty`, `wait: on channels none of which can proceed`, `waiting for the Shared guard`, `waiting for the RwShared guard`, `waiting on a
  socket`, `waiting for a nursery join` (the end of a `parallel`), `waiting for a daemon join` (the end of a test).
- A pool job is listed under the worker that runs it. A queued job is not listed. `shutdown()` and `Task.get()` wait on a channel, so they show as
  `recv() on an empty channel`.
- A task blocked in a generator lists the generator's frames and the frames that resumed it.
- Tasks stuck in one `parallel` block are not reported while any other task runs: the run hangs, as in Go.
- **In `chezzi test`** only that test fails, its tasks are dropped, and the next test runs. The file's daemons that are blocked come last in the list.
  A `Shared` or `RwShared` guard that a dropped task held stays locked: a later use of that box waits forever and is listed.
  `--errors=json` gives the first line as `message` and the list as `tasks`:
  `[{"wait", "file", "line", "col", "frames": [{"function", "file", "line", "col"}]}]`.
- If the system refuses a thread, a wait that cannot block faults at once: `deadlock: recv() on an empty channel: no runnable
  task can send.` That one is an ordinary fault, and it lists no tasks.

### Print order

One `print` writes whole lines, but the order of prints from different tasks is not fixed, and a cancelled task's printed lines stay. In a
test, compare the set of lines, the exit code and whether a `defer` ran.

---

### `--threads=N` means N CPU runners

At most N threads run Chezzi code at once, `main` included, as Go's `GOMAXPROCS`. `--threads=1` runs tasks one at a time, so use it to repeat
a concurrency bug. A task that loops, also inside a callback or a pool job, does not stop the others at any N.
