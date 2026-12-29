## 11b. Concurrency: `spawn`, `parallel`, `wait`

```chezzi
fn square(n: int, out: Channel[int]) {
    out.send(n * n)
}

ch := Channel[int]()
parallel {                      # joins the tasks spawned directly in it
    spawn square(2, ch)         # a call
    spawn { ch.send(100) }      # a block
}
wait {                          # takes the first ready arm
    r := ch.recv(): print(r)
    else: print("empty")
}
```

A `spawn` that is not directly in a `parallel` block is a daemon: nothing waits for it, and it dies when the main task
ends.

The full reference is `chezzi docs concurrency`:

| topic | chapter |
|---|---|
| `spawn`, `parallel`, the memory model, data races | [model](../concurrency/01-model.md) |
| `Channel`, `pmap`, `Broadcast` | [channel](../concurrency/02-channel.md) |
| `Shared`, `RwShared`, `Atomic`, `AtomicInt`, `timer`, `wait` | [shared state and timers](../concurrency/03-shared-and-timers.md) |
| `std.cancel`, cancellation points, `defer` under a cancel | [cancellation](../concurrency/04-cancel.md) |
| blocking calls, daemons, `Executor` | [blocking tasks](../concurrency/05-blocking-tasks.md) |
