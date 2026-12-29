# Chezzi — Concurrency & Parallelism (`spawn` / `parallel`)

`spawn` starts a task, and `parallel` waits for the tasks spawned directly in it. All tasks share one heap, as in Go, and
pass values through a `Channel` or a `Shared` box. Tasks run on all CPU cores, and a task that waits does not stop the
others. There is no `async` and no `await`.

| file | topic |
|---|---|
| 01-model.md (this file) | memory model, `spawn`, `parallel`, when tasks run |
| [02-channel.md](02-channel.md) | `Channel[T]`, `pmap`, `Task`, `Broadcast`, `trip()` |
| [03-shared-and-timers.md](03-shared-and-timers.md) | `Shared[T]`, `Atomic[T]`, `AtomicInt`, `RwShared[T]`, concurrent collections, `timer(ms)`, `wait` |
| [04-cancel.md](04-cancel.md) | `std.cancel`, cancellation points, `defer` under a cancel, the deadlock report |
| [05-blocking-tasks.md](05-blocking-tasks.md) | what blocks and how, sockets, what crosses a task boundary, daemons, the `Executor` pool |

How the scheduler works inside: [`concurrency-runtime.md`](../../design/concurrency-runtime.md).

---

## 1. Overview

- **A task shares the parent's values.** Nothing is copied. A write that another task reads needs an order: the end of a
  `parallel` block, a `Channel` or a box.
- **A `spawn` directly in a `parallel` block** ends before the block does. **Any other `spawn`** is a daemon, as Go's
  `go f()`: nothing waits for it.
- **`Channel[T]`** is a queue that hands over values. **`Shared[T]`** is a box that one task writes at a time (Go's
  `sync.Mutex` around one value).

---

## 2. The memory model: one heap, Go's rules

A send, a `spawn` argument and a store in a box cost the same for a value of any size, because only a handle moves.

### Tasks share the parent's values (the Go rule)

These are the parent's objects, not copies: a captured local, an argument of `spawn f(xs)`, the receiver of
`spawn obj.m()` and what an `Executor` job captures. A loop variable is new in each iteration.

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

**A task reads the live global**, at every call depth and in a pool job. It sees a global that is first set after an
earlier `parallel` block, and a write that the main task makes between two spawns. The other tasks see its own writes
(`q.push(x)`, `m[k] = v`, `p.x = 1`, a new value for the name) once a `Channel`, the end of the block or a box orders
them.

### Data races

Two tasks that use one value at the same time, and at least one of them writes, race. A race is a bug in your program, as
in Go:

```chezzi
counter := 0
parallel {
    for _i in 0..1000 {
        spawn {
            counter = counter + 1   # a data race: the result is undefined
        }
    }
}
```

For a counter use `Shared[T]` with `update`, or an `AtomicInt`. For other state that two tasks write, use `Shared[T]`,
`RwShared[T]`, `Atomic[T]` ([03-shared-and-timers.md](03-shared-and-timers.md)) or a `Channel[T]`. Lists, maps and sets
take no lock. Chezzi has no race detector.

A race never reads freed memory, never crashes the VM and never shows an object before its contents. It can give:

| where | what you can see |
|---|---|
| any value | an old value |
| a list or a map | a value of another entry, a mixed map entry, a key that is there but not found |
| an index | an ordinary fault, `index 3 out of bounds (len 2)`, that `recover` catches |
| removes and inserts on one map or set | a lost key; `len()` is off while they run, and right when they are done |
| writes to one map (`m[k] = v`, `insert`, `merge`, `update`) | another key's value overwritten, or a key twice. Go stops with "concurrent map writes"; Chezzi goes on with a wrong map |
| two tasks that step one iterator | an item twice, or an item skipped |

A garbage collection pauses all tasks. It first waits for a builtin that is in a long computation, so the other tasks wait
too. It does not wait for a task that sleeps or waits, or for a C call.

### Arguments, environment and stdin

All tasks see the same `std.os.args`, environment and stdin. Any task may call `io.read_line()` or `io.input()`. Each line
goes to exactly one task, but which one is not fixed. To control that, read in one task and send the lines on a
`Channel[str]`. `None` means the end of stdin. A read that waits does not stop other tasks.

---

## 3. Surface syntax

`spawn` is a statement with two forms:

```chezzi fragment
spawn worker(1, ch)        # a call

spawn {                    # a block
    x := heavy(1)
    ch.send(x)
}
```

The receiver and the arguments are evaluated in the parent, at the `spawn`. The call runs in the task, and it may wait:
`spawn ch.send(v)`, `spawn ch.recv()`, `spawn l.accept()`.

Anything else is a parse error: ``spawn requires a function or method call (`spawn f(x)`) or a block (`spawn { … }`)``.
What can be called: [`10-errors.md`](../syntax/10-errors.md), "What `defer` (and `spawn`) can call".

**What cannot leave a `spawn` block.** A task has no caller, so these are compile errors, also in an `if`, `for`, `match`
or `wait` arm in the block. The error names the innermost block around the statement.

| in the block | error |
|---|---|
| `return` | `'return' is not allowed inside a spawn block: a spawned task has no caller to return to` |
| `break`, `continue` | `'break' is not allowed inside a spawn block: a spawned task runs outside the loop` |
| `?`, `?.` on a `T!E` | `'?' is not allowed inside a spawn block: a spawned task has no caller to propagate to` |

- The `?` error does not depend on the return type of the function around it. A `recover` or `defer` around the `spawn`
  does not change it. Send the error on a channel, or `match` it in the task.
- Allowed: a `break` of a loop inside the task; a `return` or `?` in a `parallel` body, or in a `fn` or closure declared
  in the task; a `?` in a `recover` inside the task; a `?` in an argument, `spawn f(g()?)`, which runs in the parent.
- A `?` in a `defer` inside the task gives the error for `defer`.

A `parallel` block waits at its `}` for all its tasks, so you need no `WaitGroup`:

```chezzi
fn worker(id: int, prefix: str, out: Channel[str]) {
    out.send("{prefix}-{id}")
}

ch := Channel[str]()
parallel {
    spawn worker(1, "task", ch)
    spawn worker(2, "task", ch)
}
# both workers are done here
for _ in 0..2 {
    print(ch.recv())
}
```

### A spawned task's two error channels

| the spawned call | what happens |
|---|---|
| **returns a value**, also an `!e` | the value is dropped, with no message |
| **faults** (a runtime error, a `panic(...)` that nothing catches) | the `parallel` block stops its other tasks and raises the fault. If no `recover` around the block catches it, the program ends with exit code 1. A daemon's fault ends the program |

`recover` and `defer` see only a fault. So a block that ended does not prove that the work succeeded. To know, send the
results on a `Channel[T]` or count them in a box, and read after the block:

```chezzi fragment
served := AtomicInt(0)
parallel {
    for _ in 0..n {
        spawn client(addr, served)     # a client adds 1 only when it succeeded
    }
}
print(served.load())                   # every client is done: the count is final
```

A full program: `examples/concurrency/echo_server.chz`.

### Nursery scoping rules

A nursery is the group of tasks that a `parallel` block waits for.

- **A `spawn` directly in a `parallel` block joins at the block's end**, also under an `if` or a `for` in that block. A
  nested `parallel` joins at its own `}`. So a task cannot outlive its block.
- **Any other `spawn` is a daemon.** It ends when the main task ends. Full rules:
  [§8](05-blocking-tasks.md#8-daemon--background-tasks).
- **"Directly" means in the text of the block.** A function that the block calls, a closure, a `spawn` body and a `defer`
  body are separate, so a `spawn` in one of them is a daemon:

  ```chezzi fragment
  fn helper() {
      spawn g()            # a daemon: `helper` has no `parallel` of its own
  }

  parallel {
      helper()             # this block does not wait for g
  }
  print("after")           # g may still run
  ```

- **For a background task that must finish**, spawn it in an outer `parallel`:

  ```chezzi fragment
  parallel {
      spawn logger(ch)              # lives as long as this block
      parallel {
          spawn worker(1)
          spawn worker(2)
      }                             # the workers are done; logger still runs
      handle_requests()
  }                                 # logger is done
  ```

- For a task that must outlive its block, use a daemon or an `Executor`
  ([05-blocking-tasks.md](05-blocking-tasks.md#8-daemon--background-tasks)).

---

## 4. Execution semantics

### When a task starts, and when it is done

- **Start:** at its `spawn`. The parent goes on with the next statement at once and does not wait.
- **Done:** by the `}` of its `parallel` block. A daemon has no such point.

The task runs at the same time as its siblings and as the code after the `spawn`, and no order between them is defined. A
`parallel` inside a task works the same way. The first task that faults stops its siblings, and the `parallel` statement
raises the fault.

```chezzi
import std.time

print("A")
spawn {
    print("SPAWNED")
}
time.sleep_ms(300)      # the daemon runs during the sleep; without it, main could end first and kill the daemon
print("B")              # A, SPAWNED, B
```

### Output ordering: streaming CLI vs buffered sink

`chezzi run` writes each `print` at once, as whole lines. Lines of different tasks, daemons and pool jobs come in the
order in which they happen to run, so do not build a program or a test on that order. Short tasks often look ordered only
because they do not overlap. For ordered output, collect the results (from a pool: `submit`, then `Task.get()`) and print
them in one task.

Printed lines stay when the task is cancelled, or when `main` ends and kills the daemon. A program that embeds Chezzi and
collects the output gets the output of a `parallel` block's tasks at the end of the block, in task order.

### Early exit from a `parallel` cancels silently

A `return`, `?`, `break`, `continue`, a fault or a cancel that leaves a `parallel` body early cancels the block's tasks.
It prints nothing about that. The order is:

| how the block ends | order |
|---|---|
| early | 1. the block's own `defer`s; 2. its tasks are cancelled, and the block waits until their `defer`s have run; 3. the `defer`s of the blocks around it |
| it reaches its `}` | 1. wait for the tasks; 2. the block's own `defer`s |

- So a `defer` of an outer block sees what a cancelled task's `defer` wrote, and at a normal end a `defer` of the block
  can close a channel that the tasks sent on.
- The order does not depend on where the `recover` that catches the fault is: in the same function, in a caller, around an
  `if` or a loop, or outside a callback that a builtin calls.
- `--timeout` and `--max-heap` in a task that is not cancelled run the `defer`s of every block, innermost first, and wait
  for no task. In a task that is already ending from a cancel, the order is the one for an early end.
- A fault cancels only the `parallel` blocks that it leaves. A daemon that the function started goes on, if a `recover`
  catches the fault.
