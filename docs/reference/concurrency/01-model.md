# Chezzi — Concurrency & Parallelism (`spawn` / `parallel`)

Chezzi's concurrency takes **Go's memory model**: every task of a run allocates in one heap, a task
gets the parent's values by handle, and a **first-class channel** hands over the value itself. The
surface is the **goroutine feel** (`spawn`, cheap, no `async` colouring) plus a
**structured-concurrency nursery** (`parallel`) that joins the tasks spawned directly in it. Any
other `spawn` is a daemon, as with Go's `go f()`. A data race is the program's
bug, as in Go, and the VM stays memory-safe under it ([§2](#data-races)). No container takes a lock
per operation, so the single-threaded fast path pays no lock.

The engine is a real OS-thread M:N work-stealing scheduler with reduction-counting preemption, a
dirty/blocking pool, and an epoll/kqueue netpoller behind non-blocking `std.net`. `spawn` is legal
anywhere; only a `spawn` directly in a `parallel` block is joined
([§3](#nursery-scoping-rules)). Scheduler internals:
[`docs/design/concurrency-runtime.md`](../../design/concurrency-runtime.md).

Chapters:

| file | topic |
|---|---|
| 01-model.md (this file) | model, surface syntax, execution semantics |
| [02-channel.md](02-channel.md) | `Channel[T]`, `std.concurrency` `pmap`, `Task`, `std.concurrency.broadcast`, `trip()` |
| [03-shared-and-timers.md](03-shared-and-timers.md) | `Shared[T]`, `Atomic[T]`, `AtomicInt`, `RwShared[T]`, concurrent collections |
| [03-shared-and-timers.md](03-shared-and-timers.md) | `timer(ms)`, `wait` |
| [04-cancel.md](04-cancel.md) | `std.cancel`, cancellation points, `defer` under cancel |
| [05-blocking-tasks.md](05-blocking-tasks.md) | blocking-context table, sockets, schedule-dependence checks |
| [05-blocking-tasks.md](05-blocking-tasks.md) | what crosses a task boundary, and how |
| [05-blocking-tasks.md](05-blocking-tasks.md) | daemon tasks and the `std.concurrency.executor` pool |

---

## 1. Status & lineage

- **Model:** one heap per run, collected with the world stopped. Tasks share values by handle (Go).
  A write that another task reads needs an order: a join, a `Channel` or a box.
- **Surface:** `spawn` (a statement, goroutine-feel). Directly in a `parallel` block it joins at
  the block's end; anywhere else it is a daemon. No `async`/`await` colouring, no `WaitGroup`.
- **Primitives:** `Channel[T]` (the sync primitive: a queue that hands over each value by handle)
  and `Shared[T]` (a box whose writes run under its guard, Go's `sync.Mutex` around one value).
- **Staging:** the surface, type system and semantics shipped first on a sequential executor; the
  M:N OS-thread engine came later behind the same syntax. Tasks start at their `spawn` and
  interleave ([§4](#4-execution-semantics)).

---

## 2. The memory model: one heap, Go's rules

Until 2026-10, each task had its own heap, and a value that crossed a task boundary was deep-copied.
The shared heap replaced that model with Go's (M1 to M3, 2026-10). The old reason to reject Go was the cost of
`Rc`→`Arc` on every value. That reason did not hold: a `Value` is one word with no reference count,
so a shared heap needed atomic slots and a stop-the-world collector, not a new value model. The open
work: [`backlog.md`](../../contributing/backlog.md#shared-heap).

### Memory picture: one heap per run, channel between

```
 task 1 ──send──┐
 task 2 ──send──┼──►  main task          all tasks allocate in ONE heap per run
 task 3 ──send──┘   ┌──────────────────┐
                    │ results: [...]    │  the GC stops every thread that runs VM code
                    └──────────────────┘  a channel hands over the value itself (M3.2)
```

A run owns one heap. A collection stops every thread that runs VM code, marks every root (running
threads, detached threads, parked fibers, `Shared` boxes), then sweeps. A thread that blocks (a
channel wait, a sleep, a socket or file read, a subprocess wait, an `extern` C call) detaches first,
as Go's `entersyscall` does, so a blocked thread never delays a stop. M3.2: a channel, an `Atomic`
and a Task's outcome hold the value itself, so the tasks that pass it share the one object (Go).
M3.4: a `spawn`'s arguments and receiver, a `spawn` block's captures and a pool job's
closure pass by handle too, so a task shares the parent's values.

Known limits:

- A CPU-bound inline native fn that never reaches a safepoint delays a stop until it returns. A C
  call runs detached and delays no stop.

### Data races

The shared heap takes Go's rule. A data race is the user's bug, and
the heap stays memory-safe. Two threads that race on one list or one map can see:

- a wrong value (an old one, or one from another entry),
- a torn read of a multi-word entry (a map entry is four words; a `Value` and a map index slot
  are one aligned word each, so they never tear),
- a missed map hit,
- a task fault: the op's own out-of-range error (`index 3 out of bounds (len 2)`), which
  `recover` catches, as Go's index panic is one `recover()` catches. A racy op reads one
  snapshot of the buffer and checks its index against that snapshot's length, so it never
  panics the VM; a probe whose entry another thread removed is a miss. Gate:
  `racy_container_ops_never_panic` (a grid of every container read and write op against a
  shrinking thread, 10,000 rounds, also under `CHEZZI_GC_STRESS=1`).

A race never reads freed memory. A list, map or set buffer that grows, or that a sort or a cleanup
after removes replaces, retires; only the stop-the-world GC frees it, when no thread holds a pointer into it.
Gate: `two_vms_race_on_one_list_and_map_without_uaf` (two threads, 10,000 ops each, also under
`CHEZZI_GC_STRESS=1`).

A race never sees an object before its contents (the publish rule). A `Value` slot (a list or
map slot, a struct field, a cell, a module global) stores with Release and loads with Acquire, so
a thread that reads a `GcRef` also sees the object it names, as Go's `publicationBarrier` after a
malloc gives. A lock or a channel gives the same order. A byte or an int word stays Relaxed: no
pointer comes from it, so a race on it gives a wrong value only.

A race never sees a torn header (the mutation rule). An op that changes a live object writes
through atomic slots (a struct field, a cell, a cursor position, a buffer slot) or under a lock
(a module's name table), never through a `&mut` over the whole object, and never replaces the
whole object. Only an object that a call built and has not published yet takes a `&mut`. Gate:
`shared_object_mutation_grid` (one thread writes struct fields, a cursor, a cell and a module's
names; the other reads them; 10,000 rounds, also under `CHEZZI_GC_STRESS=1`).

Known limits:

- A racy map probe can give a wrong or a missing hit.
- Racing removes and inserts on one map or set can lose a key. Once they are done, `len()` is
  the number of entries the map holds (2026-12-26); while they run it can be off by the ones in progress.
- A racy map upsert (`m[k] = v`, `m.insert(k, v)`, `m.merge(o)`, `m.update(o)`) can write over
  another key's value or insert a duplicate key: two threads probe, then one moves the entries
  before the other writes. The map stays memory-safe and gives no panic. Go's runtime reports
  "concurrent map writes" and stops; Chezzi gives a wrong map.
- Two threads that step one cursor can both get the same item or skip one.
- A stop of the world waits for a native loop or C call (the limit above).
- `CHEZZI_GC_STRESS=1` with two or more threads runs them one at a time: each thread asks for a
  stop at each instruction and waits out the other thread. Stress hides races; the race test asks
  for a stop from one thread only.
- Miri and TSan cannot run on the development box, so no sanitizer checks the race test.

The **process** is one process: a task inherits the parent's `std.os.args`
and env, and **stdin is ONE source every task shares** (Go's `os.Stdin` / Python's `sys.stdin`, not
entry-task-owned). Any task may `io.read_line()` / `io.input()`; a line goes to **exactly one** task
(never duplicated, never dropped); **which** task gets it is nondeterministic — order it
yourself (entry task reads, fans out over a `Channel[str]`), exactly as with concurrent `print`. `None`
means stdin is exhausted. A blocked read demotes its worker, so it pins no core worker; details in
`chezzi docs std.io`.

### Tasks share the parent's values (the Go rule)

A spawned task holds the parent's values by handle, as a goroutine does (M3.1 for module globals,
M3.4 for the rest). A captured local is one cell that the task and the parent share; a loop
variable gets a cell per iteration (Go 1.22). A `spawn f(xs)` argument, a `spawn obj.m()` receiver
and an `Executor.submit(f)` job's captures are the parent's objects, not copies:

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
        _ := done.recv()    # waits for fill's write: two writes to xs need an order
        xs[1] = 1
        n = 5
    }
    spawn fill(xs, done)
}
print(xs.len(), n)          # 2 5
```

Go prints `2 5` for the same program (`go func() { <-done; xs[1] = 1; n = 5 }()`), and
`go run -race` reports no race. The `done` channel orders the two writes to `xs`. The join orders
the tasks' writes before the parent's read. Two tasks that write one value without a `Channel`, a
join or a box (`Shared[T]`, `RwShared[T]`) between them race, and a race is the program's bug:

```chezzi
counter := 0
parallel {
    for _i in 0..1000 {
        spawn {
            counter = counter + 1   # a data race, as in Go: the result is undefined
        }
    }
}
```

Share a counter through `Shared[T]` (`update` runs under the box's guard) or an `AtomicInt`.
`tests/chz/spec/spawn_handle_test.chz` pins the rule (Go goldens in its header).


**A task reads the live global — at every depth.** There is no per-task view: a global first
initialized *after* an earlier nursery is visible, a write by the root task between two spawns is
visible to the second task, and a task's own write (in-place, `q.push(x)`, `m[k] = v`, `p.x = 1`, or
by reassignment) is visible to the parent and to every other task once the two are ordered by a
`Channel`, a join or a box. A pool job reads the same globals. To share mutable state that
two tasks write concurrently, use `Shared[T]` / `RwShared[T]` / `Atomic[T]`
([03-shared-and-timers.md](03-shared-and-timers.md)) or a `Channel[T]`.

**The trade:** a send, a spawn argument and a box store cost one word whatever the value's size,
and a race is your bug, as in Go. Go finds a race with `go run -race`; Chezzi has no race detector
([`backlog.md`](../../contributing/backlog.md#shared-heap)).

---

## 3. Surface syntax

`spawn` is a **statement** in two forms:

```chezzi fragment
spawn worker(1, ch)        # form 1: spawn a named call (Go's `go f(x)`)

spawn {                     # form 2: spawn an anonymous block (a statement, not an expr)
    x := heavy(1)
    ch.send(x)
}
```

A one-line `spawn f(args)` and the block form run the same way: the receiver and the arguments are
evaluated in the parent at the `spawn`, the call runs in the task, and a call that waits
(`spawn ch.send(v)`, `spawn ch.recv()`, `spawn l.accept()`) parks like any other.

The target is a call or a block, as for `defer`: `spawn x` is a parse error, ``spawn requires a function or method call
(`spawn f(x)`) or a block (`spawn { … }`) ``. What can be called:
[`10-errors.md`](../syntax/10-errors.md), "What `defer` (and `spawn`) can call".

**What cannot leave a `spawn` block.** A task has no caller, so each of these is a compile error, also in an `if`, `for`,
`match` or `wait` arm in the block. The error names the innermost block that the statement is in.

| in the block | error |
|---|---|
| `return` | `'return' is not allowed inside a spawn block: a spawned task has no caller to return to` |
| `break`, `continue` | `'break' is not allowed inside a spawn block: a spawned task runs outside the loop` |
| `?`, `?.` on a `T!E` | `'?' is not allowed inside a spawn block: a spawned task has no caller to propagate to` |

- The `?` error does not depend on what the enclosing function returns, and holds under a `recover` or `defer` around the
  `spawn`. Send the error on a channel, or `match` it in the task.
- Legal: a `break` of a loop inside the task; a `return` or `?` in a `parallel` body or in a nested `fn` or closure
  declared in the task; a `?` in a `recover` inside the task; a `?` in an argument of `spawn f(g()?)`, which runs in the
  parent.
- A `?` in a `defer` inside the task is the `defer` error.

An explicit `parallel` nursery joins all children at its `}`:

```chezzi
fn worker(id: int, prefix: str, out: Channel[str]) {
    out.send("{prefix}-{id}")
}

fn main() {
    ch := Channel[str]()
    label := "task"
    parallel {                          # nursery — joins all children at the `}`
        spawn worker(1, label, ch)     # the task gets 1, label and ch by handle
        spawn worker(2, label, ch)
    }
    # reaching here ⇒ both workers finished. No WaitGroup, no leaks.
    for _ in 0..2 {
        print(ch.recv())               # each recv hands over a worker's string
    }
}

main()
```

Reaching the `}` guarantees every spawned child has finished — no `WaitGroup`, no `Done()` to
forget, no leak.

### A spawned task's two error channels

The two channels differ, as they do in Go:

| what the spawned callee does | what the nursery does |
|---|---|
| **returns a value** — including an `!e` from a `-> T!` callee | **discarded.** `spawn f(x)` is a statement; there is no place for a return value to go, exactly like Go's `go f(x)`. |
| **faults** (a runtime error, an uncaught `panic(...)`) | **aborts the nursery** and the program, rc=1 — as a panicking goroutine takes down a Go process. |

Measured Go 1.26.5, the ancestor that owns this seam:

```go
// program 1 — the error channel: the returned value is dropped, main completes.
func main() {
	var wg sync.WaitGroup
	wg.Add(1)
	go func() { defer wg.Done(); _ = errors.New("boom") }()
	wg.Wait()
	fmt.Println("main finished normally")   // prints; rc=0
}

// program 2 — the fault channel: the panicking goroutine kills the process.
func main() {
	go func() { panic("boom") }()
	time.Sleep(200 * time.Millisecond)
	fmt.Println("main continued")           // NEVER prints — "panic: boom" + stack, rc=2
}
```

(rc=2 is the `go build` binary; `go run` wraps it and exits 1 while printing `exit status 2`.)

**To observe what a task produced, collect it explicitly** — send it on a `Channel[T]`, or reduce it
into a `Shared[T]`/`AtomicInt`, then read after the join:

```chezzi fragment
served := AtomicInt(0)
parallel {
    for _ in 0..n {
        spawn client(addr, served)     # a client bumps `served` only when it really succeeded
    }
}
print(served.load())                   # the nursery has joined — the count is final and real
```

`examples/concurrency/echo_server.chz` is the worked version. A `T!E` returned by a spawned callee and never
collected is silently gone, so **never conclude "it worked" from a nursery that merely finished** —
count what happened.

`recover` + `defer` compose with the fault channel only.

### Why a nursery, not a `WaitGroup`

`WaitGroup` is manual (`Add`/`Done`/`Wait` — forget one and you leak or deadlock) and
**unstructured** (a goroutine's lifetime isn't tied to any scope). The nursery *is* the join: a task
spawned directly in a `parallel` block **cannot outlive the block**, so the block cannot leak it,
and a *fault* has an obvious home (the join surfaces it). A **returned `!e`** does not: the nursery discards it, exactly
like Go. This is **structured concurrency**: Python `trio` / `asyncio.TaskGroup`, Kotlin
`coroutineScope`, Swift `TaskGroup`, Java `StructuredTaskScope`.

### Nursery scoping rules

- **A `spawn` directly in a `parallel` block joins at the block's end**, also under an `if` or a
  `for` in that block. A nested `parallel` joins earlier, at its own `}`.
- **Any other `spawn` is a daemon**, as with Go's `go f()`: nothing waits for it, and it dies when
  the main task ends. The full rule is in [§8](05-blocking-tasks.md#8-daemon--background-tasks).
- **A task *starts* at its `spawn`, not at that join** — Go's `go f()` ([§4](#4-execution-semantics)).
  The join is a **completion** barrier and nothing more: it guarantees the task is *done* by the
  `}`, never that it could not have started (and printed) earlier.
- **"Directly" is lexical.** A helper called from the block, a closure, a `spawn` body and a
  `defer` body are their own bodies, so a `spawn` in one of them is a daemon:

  ```chezzi fragment
  fn helper() {
      spawn g()            # a daemon: `helper` has no `parallel` of its own
  }

  parallel {
      helper()             # this block does not wait for g
  }
  print("after")           # g may still be running
  ```

- **A background task that must finish = an outer nursery.** Spawn it into a *higher* `parallel`
  that spans the lifetime you want:

  ```chezzi fragment
  parallel {                        # app-lifetime nursery
      spawn logger(ch)             # "background": lives as long as THIS block
      parallel {                    # short-lived inner work
          spawn worker(1)
          spawn worker(2)
      }
      # inner joins here; logger still alive
      handle_requests()
  }
  # outer `}`: logger joins here
  ```
  For a task that must outlive its block, use a daemon or an `Executor`
  ([05-blocking-tasks.md](05-blocking-tasks.md#8-daemon--background-tasks)).

---

## 4. Execution semantics

### When a task starts, and when it is done

Two separate guarantees; do not conflate them:

- **start** — a task starts **at its `spawn`**, running concurrently with the code after it. This
  is Go's `go f()`.
- **completion** — a `parallel` block's join at its `}` waits until every task of that block
  has finished. It guarantees the task is *done* by the barrier; it says nothing about when it
  *started*. A daemon has no join.

How a `parallel` block runs (`chezzi run`):

1. Executing `spawn X` **evaluates the call's callee + arguments eagerly, at the spawn point** (Go's
   arg-evaluation timing), hands them to the task by handle
   ([§7](05-blocking-tasks.md#7-what-crosses-a-task-boundary), M3.4), and **starts** the task on the innermost nursery. **The
   parent then continues to the next statement immediately** — `spawn` does not block. A `parallel`
   nursery entered **inside a spawned task** starts the same way, at every worker count: its tasks
   run on the existing workers without adding an OS thread, and the owner parks at its join,
   releasing its worker. A `return`, `?`, `break` or `continue` out of such a nursery parks the owner
   the same way until its cancelled tasks settle. How runners are claimed and reused:
   [`concurrency-runtime.md`](../../design/concurrency-runtime.md#runner-claims).
2. The task runs **concurrently** with the statements that follow it and with its siblings. There is
   no FIFO order between tasks and no defined order against the parent's own statements.
3. The first task to error **aborts the remaining siblings** and propagates out of the `parallel`
   statement (composes with `recover` / `defer`).
4. At the **barrier**, the parent waits for every task, then proceeds past the block.

```chezzi
import std.time

print("A")
spawn {
    print("SPAWNED")
}
time.sleep_ms(300)
print("B")
```

`chezzi run` prints `A SPAWNED B` — the same as the paired Go program (`go fmt.Println("SPAWNED")`,
go1.26.5). The task is a daemon and runs *during* the sleep. Without the sleep, the main task could
end first and kill it.

Because a task is already running, a **live consumer can wait on a producer mid-flight**:

```chezzi
ch := Channel[int]()
spawn {
    ch.send(1)
}
print(ch.recv())    # 1 — the spawned sender is running, so the recv is satisfiable
```

### Output ordering: streaming CLI vs buffered sink

A concurrent task's stdout is a **private per-task buffer flushed at the join, in task order**, under
the **buffered** sink — every Rust test helper and every embedder. `chezzi run` **streams** instead:
a `print` reaches the real fd at the moment it runs (line-atomic, never withheld), so on the real CLI
a task's output interleaves with the parent's and with its siblings' in **completion** order.
A daemon has no join, so its group shares one buffer: what a daemon prints is kept at the print, also
when `main` ends while the daemon still runs.
Cross-task print order is nondeterministic by contract; do not build a program (or a golden) on it.
`tests/golden/concurrency/implicit_nursery.chz` shows a daemon and a `parallel` join, and orders its output with a
channel and the join, so it prints the same under every sink. A cancelled task's
already-printed lines are kept, not retracted.

**This covers pool jobs exactly as it covers `spawn`ed tasks.** A job runs inside a worker daemon,
so its output is kept (or streamed under the CLI) at the moment it prints — in completion order, never
submission order. Three jobs that each `print` once and
return usually seem ordered because they are too short to overlap; give them real work and they
interleave. If you need ordered output, collect the results (`submit` and `Task.get()`) and print
them yourself after `shutdown()`.

### Early exit from a `parallel` cancels silently

A `break`/`continue`/`return`/fault that leaves a `parallel` body early **cancels** the nursery's
tasks, and prints **nothing** about it. A task starts at its `spawn`, so there are no unstarted tasks
to count. `trio` and `asyncio.TaskGroup` are silent here too.

The order is innermost-first, and every exit but fall-through takes it. A `return`, `?`,
`break`, `continue`, a fault (a `panic`, an index fault, a child's fault) or a cancel runs the
`parallel` block's own defers, then cancels its children and **waits** for them to finish
unwinding (their defers run), and only then runs the enclosing blocks' defers. This holds
wherever the `recover` that catches a fault sits: in the same function, in a caller, around
an `if` or a loop, or outside a hook or callback that a builtin calls. A defer that flushes a
log channel therefore sees what a cancelled child's defer wrote, and a defer that receives from
a child still has its sender. Go does the same (`cancel()` + `wg.Wait()` before the function
returns) and so does `asyncio.TaskGroup`.

Normal fall-through is the exception: a `parallel` block that reaches its `}` joins its
children first, then runs its own defers, so a defer can close a channel the children sent on.

A hard halt (`--timeout`, `--max-heap`) in a task that is not cancelled runs every block's
defers, innermost first, and joins no block: the run is ending, and a child that waits would
stall the halt. In a cancelled task that is already unwinding, a hard halt leaves each block
the same way as any other exit.

A fault that leaves a function cancels only the `parallel` blocks it leaves. It does not reach a
daemon that function started: if a `recover` catches the fault, the daemon keeps running.
