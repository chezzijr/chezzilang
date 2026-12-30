## 6. `Shared[T]` — the cross-task mutable box

Tasks share values by handle ([§7](05-blocking-tasks.md#7-what-crosses-a-task-boundary)), so two tasks that write one value
without a lock race. Put state that several tasks write in a `Shared[T]`: a box with one value and one guard (a lock).

```chezzi
import Shared from std.concurrency

s := Shared(0)
parallel {
    spawn bump(s)          # each task gets the same box
    spawn bump(s)
}
print(s.get())             # 2

fn bump(s: Shared[int]) {
    s.update(fn(x): x + 1)
}
```

| Method | Meaning |
|--------|---------|
| `get(self) -> T` | the live value, by handle; takes the guard for the read |
| `set(self, v: T)` | stores `v`, by handle |
| `update(self, f: fn(T) -> T)` | runs `f` on the live value under the guard; the result of `f` is the new value |
| `read(self, f: fn(T) -> R) -> R` | runs `f` on the live value under the guard and returns its result |

- **Imports.** `Shared`, `RwShared`, `Atomic` and `AtomicInt` are members of `std.concurrency`: `import Shared from
  std.concurrency` (an alias works), or `import std.concurrency` and `concurrency.Shared(0)`. A whole-module import binds no
  bare name. `Channel` needs no import. `Executor` and `Task` are in `std.concurrency.executor`; `Once[T]`, `Semaphore`,
  `Event` and `Ticker` are in `std.concurrency.sync` (`chezzi docs std.concurrency.sync`).
- **The type.** `T` comes from the value, or from a declared type: `x: RwShared[Error] = RwShared(E1("a"))`. You can also
  write it: `Shared[int](0)`, and the value is checked against it. This holds for all the boxes.
- **`get()` copies nothing.** After `x := s.get()`, the write `x["z"] = 1` changes the value in the box without the guard: a
  race. Write inside `update`, or `set` a whole new value.
- **Do you need a box?** Not if one task writes the value, or if a join or a `Channel` puts the writes in order.

### Where the value lives

The box holds one value. `update` and `read` make no copy:

```chezzi fragment
s := Shared(Table(keys, 0))            # keys: 100000 items
s.update(fn(t): hit(t))                # hit: t.hits += 1; return t
n := s.read(fn(t): t.hits)
```

- **The closure is an ordinary call in the caller's task.** It can write the caller's variables and the module globals.
- A mutation inside `read` stays in the box too.
- `s.update(fn(_): G)` makes the object `G` itself the state. Store `G.copy()` to keep the two apart.
- The closure may wait (a channel, a sleep). The task keeps the guard, and every other user of the box waits, so keep it
  short.

**Re-entry and faults.**

- **A box used inside its own closure blocks for good**: `get`, `read`, `set` or `update` in an `update` or `read` of the
  same `Shared`. So do two tasks that take two boxes in opposite order. Once every task is blocked, the run ends with
  `deadlock: every task is blocked`, and lists each task as `waiting for the Shared guard` at its inner call. The exit
  status is 1 and no `recover` catches it. While another task still runs, the run hangs, as in Go.
- **A `parallel` in the closure must not use the same box in a child**: the closure holds the guard until the block ends, so
  this is the same deadlock. Pass the child the value it needs.
- A fault in the closure reaches the caller, and `recover` catches it. The box still works, with the state that the closure
  left.
- When a child of an enclosing `parallel` faults, a closure that waits is cut there. A `recover` inside the closure does not
  catch that fault.
- In `chezzi test`, a guard that a task of a deadlocked test held stays locked for the rest of the file
  ([the deadlock report](04-cancel.md#the-deadlock-report)).

**When to pick which box.**

| | `Shared[T]` | `RwShared[T]` ([§6f](#6f-rwsharedt--the-cross-task-read-write-box)) |
|---|---|---|
| lock | one user at a time | many readers or one writer |
| change | `update(f)` | `write(f)` |
| `read(f)` | readers queue | readers run in parallel |
| pick it when | you mostly write, or the reads are short | reads dominate and must not queue |

**Display rule.** `print` and interpolation show what the box holds, by structure and without a user `str` hook:
`"{Shared(P(1))}"` is `Shared(P(x=1))` also when `P` defines `str`. This holds for every box and for fault messages. It takes
no guard, so it never waits. A box that contains itself prints a cycle marker:

```
b: Shared[N?] = Shared(None)
n := N(1, b)
b.set(?n)
print(n)        # N(id=1, box=Shared(N(id=1, box=Shared(...))))
```

---

## 6b. `Atomic[T]` — the cross-task atomic box

`Atomic[T]` is a box with single-step operations in place of a closure. Use it for a counter, a flag or a compare-and-swap
loop. Use `Shared` when the change is a function of your own.

```chezzi
import Atomic from std.concurrency

a := Atomic(0)
parallel {
    for _ in 0..100 {
        spawn bump(a)
    }
}
print(a.load())            # 100

fn bump(a: Atomic[int]) {
    a.add(1)
}
```

| Method | Meaning |
|--------|---------|
| `load(self) -> T` | the value, by handle |
| `store(self, v: T)` | replaces the value |
| `exchange(self, v: T) -> T` | replaces the value and returns the **old** one |
| `cas(self, expected: T, new: T) -> bool` | stores `new` only if the box equals `expected`; returns whether it did |
| `add(self, x: T) -> T`, `sub(self, x: T) -> T` | numeric `T` only; returns the **new** value |

Each operation is atomic. An int overflow in `add` or `sub` faults, as in `+` and `-`.

**`cas` compares as a structural `==` does, and never calls a user `eq`.** So a payload that reaches a user `eq` is a compile
error. Use `Shared[K]` for it.

| payload | error starts with |
|---|---|
| a type with its own `eq` | `Atomic[K] payload defines its own 'eq'` |
| an element, entry, tuple slot, field or enum payload of such a type | `Atomic[List[K]] payload reaches 'K', which defines its own 'eq'` |

- Only the `Eq` hook counts. A method named `eq` that is static, names its parameter wrongly or returns another type is an
  ordinary method, and the type is legal.
- A payload behind a protocol type is not visible to the checker. `cas` then compares it by structure, without its `eq`.
- A function compares by identity: the same `fn` read twice is equal, two closures from two calls are not. A builtin function
  compares by name. So `a.cas(a.load(), f)` works on `Atomic[fn() -> int]`, where Go's `CompareAndSwap` panics.
- A `Channel` or another handle, an iterator and a generator also compare by identity.

**A type parameter as payload needs the bound `StructuralEq`:**

```chezzi
import Atomic, StructuralEq from std.concurrency

fn mk[T: StructuralEq](v: T) -> Atomic[T] {
    return Atomic(v)
}
```

- Without the bound: `Atomic[T] payload 'T' must carry the bound StructuralEq (import it from std.concurrency)`. This
  holds for `Atomic(v)` in a generic body too.
- Without the import: ``unknown name 'StructuralEq' in bound on 'T'; import it from std.concurrency (`import StructuralEq
  from std.concurrency`)``. `concurrency.StructuralEq` works after `import std.concurrency`.
- Each call checks its own `T`: `type K does not satisfy StructuralEq (it has the 'eq' hook)`.
- No type can implement the bound; the checker decides it from the shape of the type. A `protocol StructuralEq` of your
  own is another protocol.

### `AtomicInt` — the monomorphic **lock-free** int atomic

`AtomicInt(v)` has the methods of `Atomic[int]`, with the same results and the same overflow fault, but takes no lock. Use it
for an int counter that many tasks change: it is about 2.7 times faster than `Atomic(0)` with 8 tasks on one counter, and the
same without contention. Its operations are sequentially consistent, as those of `Atomic` are.

```chezzi
import AtomicInt from std.concurrency

a := AtomicInt(0)
parallel {
    for _ in 0..8 {
        spawn {
            for _ in 0..100000 {
                a.add(1)
            }
        }
    }
}
print(a.load())            # 800000
```

---

## 6f. `RwShared[T]` — the cross-task read-write box

`RwShared[T]` is a `Shared[T]` with a read-write lock: many readers at once, or one writer. Use it when reads dominate, such
as a config or a registry that every request reads. With many writes, `Shared` is simpler.

```chezzi
import RwShared from std.concurrency

fn put(r: RwShared[Map[str, int]], k: str, v: int) {
    r.write(fn(m): m.merge({k: v}))         # one writer
}

fn total(r: RwShared[Map[str, int]]) -> int {
    return r.read(fn(m): m.values().sum())  # many readers at once
}
```

| Method | Guard | Meaning |
|--------|-------|---------|
| `get(self) -> T` | read | the live value, by handle; write it only inside `write` |
| `set(self, v: T)` | write | replaces the value |
| `read(self, f: fn(T) -> R) -> R` | read | runs `f` on the live value and returns its result |
| `write(self, f: fn(T) -> T)` | write | runs `f` on the live value; its result is the new value |

- The closure rules of [§6](#where-the-value-lives) hold here too. A mutation inside `read` reaches the box, and it races
  with the other readers.
- No write is lost: a `set` during another task's `write` waits, then lands.
- **A waiting writer goes before new readers.** When a write ends, all readers that waited during it go before the next
  writer, so neither side starves.
- **These block for good**, as a re-entry of `Shared` does, and the deadlock report says `waiting for the RwShared guard`:
  any method inside `write` of the same box; `write` or `set` inside `read`; `get` or `read` inside `read` while a writer
  waits (with no writer waiting it works); two boxes that two tasks write in opposite order.

A task that waits for a guard, of a `Shared` or an `RwShared`, holds no thread (except in a
[host callback](05-blocking-tasks.md#blocking-context-table)).

### Fan out big shared data — use a collection

`RwShared[T]` has only the four methods above, for every `T`. For a shared container use `std.concurrency.collection`:

| collection | methods |
|---|---|
| `ConcurrentList[E]` | `len`/`at`/`slice`/`for_each`/`fold`/`push`/`snapshot` |
| `ConcurrentMap[K, V]` | `get`/`contains`/`len`/`for_each_entry`/`fold_entries`/`insert`/`remove`/`get_or_insert`/`snapshot` |
| `ConcurrentSet[E]` | `contains`/`len`/`for_each`/`fold`/`insert`/`remove`/`snapshot` |
| `ConcurrentCounter[K]` | `increment`/`add`/`count`/`total` |

```chezzi
import ConcurrentList, ConcurrentMap from std.concurrency.collection
import RwShared from std.concurrency

hits := ConcurrentMap[str, int].new()                          # an empty one
big := ConcurrentList(RwShared(List.from_iter(0..1000000)))    # wraps data you have; `big.inner` is the box

parallel {
    spawn { _ := hits.get_or_insert("a", 1) }
    spawn { print(big.fold(0, fn(acc: int, x: int) -> int: acc + x)) }
}
```

- Tasks share one collection by handle. Elements go in and come out by handle.
- **Each method is atomic**, also the ones that look and then write (`get_or_insert`, `increment`). With a raw box you
  must do both steps inside one `write`. Reads run at the same time as other reads; writes are exclusive.
- `get`, `contains`, `insert` and `get_or_insert` take constant time on average.
- **The walk rule.** `for_each`, `fold`, `for_each_entry` and `fold_entries` make a shallow copy under the read guard,
  then loop over it with no guard. A walk visits exactly the entries that were there at its start, each once. The callback
  may call any method of the same collection. To reduce a big container without the copy, use `xs.inner.read(..)`.
- To collect from many tasks, write into a **different** box, such as an `AtomicInt`.
- A container method on the box itself (`r.fold(...)`, `r.at(i)`) is a "no method" error, with the help
  `use ConcurrentList from std.concurrency.collection`.

Signatures: `chezzi docs std.concurrency.collection`.

## 6c. `timer(ms)` — the one-shot timeout channel

`timer(ms)` returns a `Channel[()]` that is ready after `ms` milliseconds. Use it as an arm of a
[`wait`](#6d-wait--racing-multiple-channel-receives) to put a limit on other channels.

```chezzi
import timer from std.time

t := timer(500)
print(t.recv())            # () after about 500 ms (`recv` gives `?()`)
```

- It is a function of `std.time`: `time.timer(ms)`, `import timer from std.time` (an alias works), or a value `f :=
  time.timer`. It is not a type: `x: time.timer` is `module 'time' has no type 'timer'`.
- Once the time has passed, **every** `recv` gives `?()`, in any task.
- A timer keeps the run alive only while a task waits on it. A timer whose `wait` took another arm does not hide a later
  deadlock.

---

## 6d. `wait` — racing multiple channel receives

`wait` is Go's `select`: it blocks until one of several channels is ready, then runs that arm. An arm receives or sends.

```chezzi fragment
fn step(orders: Channel[Order], cancels: Channel[str], outbox: Channel[Msg], next: Msg) -> !RecvError {
    wait {
        r := orders.recv():        handle(r?)       # recv-arm: `r` is an `Order!RecvError`
        last = cancels.recv() { n += 1 }            # `=` assigns an outer `last: str!RecvError`
        outbox.send(next) { sent += 1 }             # send-arm: runs once the value went out; binds nothing
        _ := timer(500).recv():    on_timeout()     # `_` drops the value
        else:                      poll_miss()      # optional: runs if no arm is ready, so nothing waits
    }
}
```

There is no `recv_timeout`: a `wait` over a channel and a `timer` does it.

**The first ready arm in source order wins**, for receives and sends. Go picks at random. With the same arms ready, a `wait`
always makes the same choice.

| arm | ready when | then |
|---|---|---|
| recv | the channel has a value | binds `?v` |
| recv | the channel is closed and empty | binds `!RecvError` |
| send | the channel is unbounded, or has room, or a receiver waits | sends the value |
| send | the channel is closed | faults `send on a closed channel` |
| off (its guard is false) | never | |

If no arm is ready, `else` runs. With no `else`, the task waits on all arms: a send or a close wakes a recv-arm, a receiver
that frees a place wakes a send-arm. If a value and a deadline race, a value that comes before the deadline wins.

**A closed channel.** Values still in the channel come first. After that the arm is ready on **every** pass of a loop, so
switch it off with a guard (Go sets the channel to `nil`):

```chezzi fragment
a_open := true
b_open := true
while a_open or b_open {
    wait {
        r := a.recv() if a_open {
            match r {
                ?v: use(v)
                !_ { a_open = false }           # `a` is closed: switch its arm off
            }
        }
        r := b.recv() if b_open {
            match r {
                ?v: use(v)
                !_ { b_open = false }
            }
        }
    }
}
```

**Syntax.** `wait { <arm>+ }`, one arm on each line. An arm is a head, then `: <expr>` or `{ … }`. `wait` is a statement and
needs at least one recv or send arm. The heads:

- **recv-arm**: `<target> := <chan>.recv()` or `<target> = <chan>.recv()`.
  - `:=` makes a variable of the arm, `=` assigns an outer variable of type `T!RecvError`, `_` drops the value.
  - Use the result as you use that of a plain `recv`: with `?`, `match` or `_ :=`.
  - A tuple target (`a, (b, c) := ch.recv()`) is a parse error. Unpack in the body: `r := ch.recv()`, then `a, (b, c) := r?`.
- **send-arm**: `<chan>.send(<value>)`, with no `:=` or `=`. The value must be assignable to the `T` of the channel.
- **`else`**: at most one, and last.

`<chan>` is any expression of type `Channel[T]`: `ch`, `chans[i]`, `get_chan()`, `timer(500)`. An arm body can change outer
variables.

| wrong head | error |
|---|---|
| `x := c.recv(1)` | `` `recv` in a wait arm takes no arguments `` |
| `c.send()` | `` `send` in a wait arm takes one argument `` |
| `try_recv`, `try_send`, any other call or value | ``a wait arm must be a recv (`v := ch.recv()`), a send (`ch.send(v)`), or `else` `` |
| `recv` or `send` of a type that is not a channel | `a wait arm must recv from or send to a Channel, found Box` |

**Guards.** A recv-arm or a send-arm may end its head with `if <guard>`. A false guard switches the arm off for this `wait`:

```chezzi fragment
paused := false
while true {
    wait {
        j := jobs.recv() if not paused: run(j?)      # in a fn that returns `!RecvError`
        p := ctl.recv() { paused = p? }
    }
}
```

- The guard is a `bool` (`wait guard must be bool` otherwise). It cannot see the variable of its own arm: `j := c.recv()
  if j > 0` is `unknown name 'j'`. `else` takes no guard (`else if c` is a parse error).
- **Guards, channels and send values are evaluated once, at the start**, from top to bottom: the guard of arm 1, then its
  channel and value, then arm 2. An arm that is off does not evaluate its channel and value.
- With every arm off and no `else`, the `wait` faults at once: `wait: every arm is off (its guard is false) and there is no
  else`. `recover` catches it.

**`break` and `continue` in an arm** act on the loop around the `wait`; with no loop, `break` is the error `break outside
loop`. In Go, `break` leaves only the `select`, so drop a `break` that ends a case when you port Go code.

A `wait` in an FFI callback, or in a `hash` or `eq` that a map lookup calls, blocks its thread. If nothing can end it, the
run hangs with no deadlock report ([blocking-context table](05-blocking-tasks.md#blocking-context-table)).
