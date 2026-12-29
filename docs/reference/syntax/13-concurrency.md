## 11b. Concurrency — `spawn` / `parallel`

This is a syntax summary. The full reference is [`concurrency.md`](../concurrency/01-model.md). `chezzi run`
uses the OS-thread M:N scheduler; set its worker count with `--threads=N` / `CHEZZI_THREADS`
(`0` = all cores).

```chezzi fragment
fn worker(id: int, prefix: str, out: Channel[str]) {
    out.send("{prefix}-{id}")
}

fn main() {
    ch := Channel[str]()
    label := "task"
    parallel {                          # nursery — joins all children at the `}`
        spawn worker(1, label, ch)     # form 1: a named call (Go's `go f(x)`); args by handle
        spawn worker(2, label, ch)
        spawn {                         # form 2: an anonymous block
            out := heavy()
            ch.send(out)
        }
    }
    # reaching here ⇒ all children finished. No WaitGroup, no leaks.
    for _ in 0..3 {
        print(ch.recv())               # each recv hands over one result
    }
}

main()
```

- **`parallel` is a nursery:** every task spawned directly inside joins at its `}`. `spawn` returns at once
  and the task starts there, beside the rest of the body (Go's `go f()`). The barrier guarantees
  completion, not start. At the `}` the block joins its tasks, then runs its own `defer`s. Any
  other exit (`return`, `?`, `break`, `continue`, a fault, a cancel) runs the block's `defer`s first,
  then cancels and joins its tasks, wherever the `recover` sits.
- **Any other `spawn` is a daemon**, as with Go's `go f()`. A helper called from the block, a
  closure, a `spawn` body and a `defer` body are their own bodies, so a `spawn` there is a daemon.
  Nothing waits for a daemon. It dies when the main task ends, without running its `defer`s, and its
  fault ends the run. The full rule: [`05-blocking-tasks.md`](../concurrency/05-blocking-tasks.md).
- **The call form takes a call**, as `defer` does (one rule and one message for both, see
  [`10-errors.md`](10-errors.md) "What `defer` (and `spawn`) can call"): `spawn x` is a parse error,
  ``spawn requires a function or method call (`spawn f(x)`) or a block (`spawn { … }`) ``.
- **`return`, `break` and `continue` inside a `spawn` block are compile errors**
  (`'return' is not allowed inside a spawn block: a spawned task has no caller to return to`;
  `'break' is not allowed inside a spawn block: a spawned task runs outside the loop`), also in an `if`/`for`/`match`/`wait` arm in the block. Send the value on a
  `Channel`/`Shared`. The error names the innermost block the construct is in. A loop inside the
  task owns its own `break`. A `return` in a
  `parallel` body (parent frame) or in a nested `fn` declared in the block is fine.
- **`?` (and `?.`) inside a `spawn` block is a compile error** (`'?' is not allowed inside a spawn
  block: a spawned task has no caller to propagate to`), whatever the enclosing function returns and
  even under `recover` or `defer`. Send the error on a channel or `match` it in the task. Legal: a
  `?` in a `parallel` body, in a nested `fn`/closure declared in the task, in a `recover`
  inside the task, and in an argument of the call form `spawn f(g()?)` (arguments run in the parent). A `?` in a `defer` inside the task is the `defer` error.

```chezzi fragment
fn fetch_all(urls: List[str]) {
    parallel {
        for u in urls {
            spawn fetch(u)    # joins at the block's end
        }
    }
    print("all fetched")      # every fetch has finished
}

fn start_logger(log: Channel[str]) {
    spawn logger(log)         # a daemon: start_logger returns at once
}
```

**Primitives** (details in [`concurrency.md`](../concurrency/01-model.md)):

| Name | From | Use |
|---|---|---|
| `Channel[T]` | global | buffered FIFO: `send`, `recv() -> T!RecvError` (`!RecvError` once closed and drained), `try_recv() -> T?`, `try_send(v) -> !TrySendError` (`Full` or `Closed`), `len`, `close`, `trip()`; `for v in ch` drains until closed |
| `Shared[T]` | `std.concurrency` | cross-task mutable box: `get`, `set`, `update(fn)` |
| `RwShared[T]` | `std.concurrency` | reader-writer sibling of `Shared` |
| `Atomic[T]` | `std.concurrency` | atomic box: `load`, `store`, `exchange`, `cas`, numeric `add`/`sub` |
| `AtomicInt` | `std.concurrency` | lock-free int atomic, same methods, about 2.7× faster than `Atomic` on a contended counter |
| `timer(ms) -> Channel[()]` | `std.time` | one-shot timeout channel: `time.timer(500).recv()` yields `?()` after about 500 ms; use it in a `wait` arm |
| `Token` | `std.cancel` | cancellation token from `cancel.manual()` / `cancel.timeout(ms)`: `cancelled()`, `done() -> Channel[()]`, `cancel()`, `reason()`, `deadline_at()`, `derive()` (a child; cancelling a parent cancels its children, never the reverse). Cooperative: poll it |

- After `close()`: `send` faults, `recv` drains then returns `!RecvError` on every call (no fault),
  `try_send` gives `!TrySendError.Closed`.
- A channel hands over the value itself (Go `chan T`): the sender and the receiver share one object.
- `std.concurrency` members import like any other: `import Shared from std.concurrency` (also with
  `as`), or `import std.concurrency` then `concurrency.Shared(0)` / `std.concurrency.Shared(0)`. A
  whole-module import binds no bare name. A generic over an `Atomic` payload needs the sealed bound
  `StructuralEq`: `fn mk[T: StructuralEq](v: T) -> Atomic[T]`.
- `std.ffi`'s `ptr` / `owned_str` / widths are type-only: `ffi.ptr(...)` is rejected.
  `time.timer` in type position is `module 'time' has no type 'timer'`.
- The ladder: a value one task writes → a value tasks share and order by a join or a `Channel` →
  `Shared[T]` (writes under a guard). See [`03-shared-and-timers.md`](../concurrency/03-shared-and-timers.md).

**`wait` (select)** races channel `recv` and `send` arms; the first ready arm wins, in source order.

- A recv arm: `r := ch.recv()` (or `result = ch.recv()`, `_ := ch.recv()`). It binds what
  `ch.recv()` returns, `T!RecvError`: take the value with `?`, `match` or `_ :=`. A tuple target
  (`a, (b, c) := ch.recv()`) is a parse error, since a `T!RecvError` is not a tuple: bind the
  result, then unpack it in the body (`r := ch.recv()` then `a, (b, c) := r?`). Go and Rust also
  bind one value in a select arm.
- A send arm: `ch.send(v)` binds nothing and is ready when the channel can take the value.
- A guard switches an arm off: `j := jobs.recv() if not paused`, `ch.send(v) if ok`. It is a `bool`,
  checked once on entry before the arm's operands, and cannot see the arm's binding. Every arm off
  with no `else` faults `"wait: every arm is off ..."`.
- An optional non-blocking `else` (last), and `timer` arms for timeouts (there is no `recv_timeout`).
- A closed and drained recv arm is ready: it is picked in source order and binds `!RecvError` (Go's
  `select` picks `<-closed`). In a loop it fires on every pass; a guard switches it off. A closed send
  arm faults `"send on a closed channel"`.
- See [`concurrency.md`](../concurrency/01-model.md) §6d,
  [`examples/concurrency/wait_select.chz`](../../../examples/concurrency/wait_select.chz) and
  [`tests/golden/concurrency/wait_send.chz`](../../../tests/golden/concurrency/wait_send.chz).

**Task boundary.** A task gets the parent's values by handle (M3.4), as a goroutine does: a captured
local, an argument and a spawned receiver are the parent's own, so a write in the task is seen after
the join (§3, "Closure capture"). A module global is the run's one copy (M3.1). Every value can
cross; a module is a qualifier, not a value. Two tasks that write one value with no join, `Channel`
or box between them race (see [§7](../concurrency/05-blocking-tasks.md)).
