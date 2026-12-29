## 5. `Channel[T]` — a mailbox outside every heap

A `Channel[T]` is a first-in, first-out queue that tasks share. A send hands over the value itself, not a copy.

```chezzi
ch := Channel[str]()       # unbounded: a send never waits
bch := Channel[int](2)     # bounded: a send waits while 2 values are queued
rch := Channel[int](0)     # rendezvous: a send waits for a receiver
ch.send("hi")
v := ch.recv()?            # "hi"; `!RecvError` once the channel is closed and empty
opt := ch.try_recv()       # None: nothing is queued
```

**`Channel[T]()` is not Go's `make(chan T)`.** Go's is a rendezvous channel: write `Channel[T](0)` for it. Prefer a
bounded or a rendezvous channel, because with an unbounded one a fast sender can fill the memory. A negative capacity
faults: `Channel capacity must be >= 0 (0 = a rendezvous channel; omit the argument for an unbounded channel)`.

| Method | Signature | Notes |
|--------|-----------|-------|
| `send` | `send(self, v: T)` | waits while a bounded channel is full, or until a receiver takes the value on a rendezvous channel. Faults on a closed channel |
| `try_send` | `try_send(self, v: T) -> !TrySendError` | never waits. `!TrySendError.Closed` on a closed channel, also a full one; `!TrySendError.Full` when a bounded channel is full or a rendezvous channel has no receiver waiting |
| `recv` | `recv(self) -> T!RecvError` | waits for a value and gives `?v`. `!RecvError` once the channel is closed and empty |
| `try_recv` | `try_recv(self) -> T?` | never waits, never faults. `?v`, or `None` when the channel is empty or closed |
| `len` | `len(self) -> int` | the number of queued values; the value of a waiting sender does not count |
| `cap` | `cap(self) -> int` | the capacity: `-1` unbounded, `0` rendezvous |
| `close` | `close(self)` | wakes every task that waits; a second call does nothing |
| `trip` | `trip(self) where T: ()` | makes the channel ready for ever ([§6c'](#6c-channeltrip--the-manual-level-trigger-latch)) |

- **One receiver gets each value**, exactly once. A `wait` with a send arm and a recv arm on one channel never takes its
  own value.
- **A sender that waits offers its value.** `recv`, `try_recv`, `for` and a `wait` arm can all take it, also on a
  rendezvous channel. `send` returns after the value is queued or taken.
- **Both sides hold one object.** A write after the send is seen by the receiver: `ch.send(xs)`, then `xs.push(3)`, gives
  the receiver the list with the 3. Two tasks that write it without an order race ([Data races](01-model.md#data-races)).
- **The capacity does not change the order of the values.** With several senders or receivers at once, whether `try_send`
  finds the channel full, or `try_recv` finds it empty, can differ from run to run.
- **A `Channel` is a value.** Send a channel over a channel to get a reply.
- **`recv` on an empty channel BLOCKS** until another task sends. When every task of the run is blocked, the run ends with
  `deadlock: every task is blocked` (Go: `all goroutines are asleep - deadlock!`). A task that runs, sleeps, or waits on
  IO, stdin or a C call is not blocked.

  **The deadlock is FATAL.** `recover` does not catch it, no `defer` runs, and the exit code is 1:

  ```chezzi
  ch := Channel[int]()
  r := recover {
      parallel {
          spawn ch.recv()
          spawn ch.recv()
      }
  }
  print("unreachable")
  ```

  | fault | does `recover` catch it? |
  |---|---|
  | an index, an overflow, a `panic`, IO, the call depth | yes |
  | a deadlock, `os.exit`, `--max-heap`, `--timeout` | no |

  A task that waits for a `Shared` guard is blocked too: two tasks that take two guards in opposite order, or an
  `s.update` inside its own `s.update`, end in this report.

  **A partial deadlock is not reported.** While any other task runs, the program hangs, as in Go. In tests,
  `chezzi test --timeout` ends it.

  How to read the report, and what `chezzi test` does: [the deadlock report](04-cancel.md#the-deadlock-report).

### Closing a channel

| on a closed channel | result |
|---|---|
| `send`, a `wait` send arm | faults `send on a closed channel`; so does a `send` that waits when the channel closes |
| `try_send` | `!TrySendError.Closed` |
| `recv`, a `wait` recv arm | the queued values first, then `!RecvError` every time |
| `try_recv` | the queued values first, then `None` |
| `for v in ch` | the queued values, then the loop ends |

A value that a receiver took before the close stays delivered, and its `send` returns normally.

`RecvError` (a struct; its `error()` is `receiving on a closed channel`) and `TrySendError` (an enum) need no import.
Handle a `recv` like any `T!E`:

```chezzi
fn take(ch: Channel[int]) -> int!RecvError {
    v := ch.recv()?              # pass the close up
    return ?(v * 2)
}

fn drain(ch: Channel[int]) -> int {
    n := 0
    while true {
        v := ch.recv() else { break }   # leave on close
        n += v
    }
    return n
}

done := Channel[bool](1)
done.close()
match done.recv() {
    ?v: print("got", v)
    !e: print(e.error())       # receiving on a closed channel
}
_ := done.recv()                 # wait for a signal; a close also ends the wait
```

A bare `ch.recv()` statement gives a warning, because it drops a `T!E`. Write `_ := ch.recv()`.

**A closed channel's `wait` arm is ready**, so it can be picked on every pass of a loop. Switch it off with a guard:
[`wait`](03-shared-and-timers.md#6d-wait--racing-multiple-channel-receives).

After `!TrySendError.Closed`, stop. Try again only on `Full`:

```chezzi
fn offer(ch: Channel[int], v: int) -> str {
    return match ch.try_send(v) {
        ?_: "sent"
        !TrySendError.Full: "try again later"
        !TrySendError.Closed: "give up"
    }
}
```

**A `Channel[T]` is an `Iterable[T]`.** `for v in ch`, a comprehension, `List.from_iter(ch)` and `Set.from_iter(ch)` take
values until the channel is closed and empty, so they wait until someone closes it. `ch.iter()` returns at once; each
`next()` on it waits for one value, and gives `None` when the channel is closed and empty.

### 5a. Scoped parallel map (`pmap`)

```chezzi
import pmap, pmap_limited from std.concurrency

print(pmap([1, 2, 3], fn(x): x * x))              # [1, 4, 9]
print(pmap_limited([1, 2, 3], fn(x): x * x, 2))   # the same, at most 2 calls at once
```

`pmap` runs one task for each element. The results come in the order of the input, and every task is done when the call
returns. A limit below 1 faults: `pmap_limited: limit must be > 0, got 0`.

### 5b. `std.concurrency.executor.Task` — result handles for `Executor` work

`ex.submit(f)` gives a job to a pool and returns a `Task[T]` at once. The pool itself is in
[05-blocking-tasks.md](05-blocking-tasks.md#8-daemon--background-tasks).

```chezzi
import Executor from std.concurrency.executor

ex := Executor.new(4)
defer ex.shutdown()
tasks := [ex.submit(fn(_): i * i) for i in 0..3]
for t in tasks {
    print(t.get())          # 0, 1, 4: the order of the submits
}
```

| Call | Behaviour |
|---|---|
| `submit[T](f: fn(cancel.Token) -> T) -> Task[T]` | never waits, never faults. `f` gets the token of its Task; write `fn(_): …` to ignore it. A job with no result is a `Task[()]`. On a pool that is shut down or cancelled, the Task is an error already |
| `Task.get() -> T!` | waits for the job, then gives `?value` or `!e`. Every call, in any task, gives the same answer |
| `Task.cancel()` | never waits. A queued job is dropped, and `get()` is `!TaskCancelled()` (`task cancelled`). A running job's token is cancelled, and the job decides when to return. A finished job keeps its value |
| `Task.done() -> bool` | never waits. True once the job returned, faulted, was cancelled or was refused, and it stays true |

- **A job's fault appears only in `get()`**, as an `!e` with the text and the `origin()` of the fault. It does not cancel
  other jobs, and `shutdown()` does not raise it. The error of a refused or cancelled job has no origin.
- **`get()` does not flatten.** If `f` returns `U!`, then `get()` gives `U!!`: write `t.get()??`, or match twice.
- **Call `get()` in the order of the submits** for the same output on every run. There is no call that waits for the job
  that ends first.

### 5c. `std.concurrency.broadcast` — one sender, many receivers

Every receiver of a `Broadcast[T]` gets every value. A slow receiver loses its oldest values and never holds up the
sender.

```chezzi
import Broadcast from std.concurrency.broadcast

b := Broadcast[int].new(2)      # each receiver holds at most 2 values
rx := b.subscribe()
for i in 1..6 {
    b.send(i)
}
print(rx.recv())     # !Lagged(Lagged(missed=3)): 1, 2 and 3 are lost
print(rx.recv())     # 4
b.close()
_ := rx.recv()       # 5
print(rx.recv())     # !Closed
```

The module also has the types `Receiver`, `BroadcastError` and `Lagged`.

| Call | Signature | Behaviour |
|---|---|---|
| `Broadcast[T].new(cap)` | `new(cap: int) -> Broadcast[T]` | a `cap` below 1 faults `Broadcast capacity must be at least 1, got <cap>` |
| `subscribe` | `subscribe(self) -> Receiver[T]` | gets every value sent after this call, in send order. After `close` the receiver is closed and empty |
| `send` | `send(self, v: T)` | does not wait for receivers, only for another `send`, `subscribe` or `close` that runs now. A full receiver drops its oldest value; with no receiver the value is dropped. After `close` it faults `send on a closed Broadcast` |
| `close` | `close(self)` | receivers still get the values already sent, then end. A second call does nothing |
| `Receiver.recv` | `recv(self) -> T!BroadcastError` | waits. `?v`; `!BroadcastError.Lagged(l)` when `l.missed` values were lost before the next one (its `error()` is `receiver lagged by 1 values`); `!BroadcastError.Closed` every time once it is closed and empty (its `error()` is `receiving on a closed channel`) |
| `Receiver.try_recv` | `try_recv(self) -> (T!Lagged)?` | never waits. `None` when no value is there, when another task is in a receive on this receiver, or when it is closed and empty |
| `for r in rx` | `r: T!Lagged` | `?v` or `!Lagged(missed)` until it is closed and empty. `Receiver[T]` is an `Iterable[T!Lagged]` |

- All receivers get the same object, as from a channel. Tasks can share a `Broadcast` and a `Receiver`.
- Two tasks that read one `Receiver` divide its values between them. `Lagged` counts only the lost ones. Give each task
  its own `subscribe()` to get every value.
- You cannot unsubscribe. A receiver that nobody reads keeps at most `cap` values.

### 6c'. `Channel.trip()` — the manual level-trigger latch

After `trip()` on a `Channel[()]`, every `recv`, `try_recv` and `wait` arm on it gives `()` at once, for any number of
receivers and any number of times. On an ordinary channel only one receiver gets each value. Use it as a "done" signal:

```chezzi
done := Channel[()]()
parallel {
    spawn { _ := done.recv() }
    spawn { _ := done.recv() }
    done.trip()                  # wakes both
}
```

A second `trip()` does nothing. The channel is not closed, so a `wait` arm gets `?()`, not `!RecvError`. On a channel of
another type `trip()` is a compile error.
