## 6. `Shared[T]` — the cross-task mutable box

> **Members of `std.concurrency`.** `Shared`, `RwShared`, `Atomic` and `AtomicInt` are ordinary
> members of `std.concurrency` (`Executor` and `Task` live in `std.concurrency.executor`): `import Shared from std.concurrency` (an alias works) binds the
> bare name, and `import std.concurrency` gives `concurrency.Shared(0)`. A whole-module import binds no
> bare name. `Channel` is global; `timer(ms)` is an ordinary `std.time` function
> ([03-shared-and-timers.md](03-shared-and-timers.md)). The small sync helpers (`Once[T]`, `Semaphore`, `Event`,
> `Ticker`) live in `std.concurrency.sync`
> (`chezzi docs std.concurrency.sync`).
> The constructors lower to dedicated opcodes, so the import costs nothing at run time.

A task shares the parent's captured locals and arguments by handle ([§7](05-blocking-tasks.md#7-what-crosses-a-task-boundary),
M3.4, the Go rule), so two tasks that write one value without a lock race. For mutable state that
several tasks write, use **`Shared[T]`** — a box whose writes run under its guard (Go's
`mu.Lock(); f(v); mu.Unlock()`).

```chezzi
import Shared from std.concurrency

s := Shared(0)             # one owner holds the value
parallel {
    spawn bump(s)          # each task gets the box by handle: one box, one guard
    spawn bump(s)
}
print(s.get())             # 2

fn bump(s: Shared[int]) {
    s.update(fn(x): x + 1)
}
```

| Method | Signature | Notes |
|--------|-----------|-------|
| `get`    | `get(self) -> T` | the live value, by handle (takes the guard for the read) |
| `set`    | `set(self, v: T)` | store `v` (by handle) |
| `update` | `update(self, f: fn(T) -> T)` | read-modify-write: `f` runs in the caller's task on the live value while the task holds the guard; `f`'s result is the new value |
| `read`   | `read(self, f: fn(T) -> R) -> R` | run `f` on the live value under the guard; return `f`'s result |

> **`get()` returns the live value; write it only inside `update`.** M3.3: a box holds ONE value by
> handle (Go `struct { mu sync.Mutex; v T }`). `x := s.get()` then `x["z"] = 1` changes the box's
> value, outside the guard: a race with another task's `update` is the user's bug, as in Go. Write
> under the guard with `update` (or `set` a whole new value).

**The ladder:** a value one task writes → a value tasks share and order by a join or a `Channel` →
`Shared[T]` (a cross-task box). A mutable value (a one-field `struct`, a `List`, …) is one object
in every task that holds it (M3.4); `Shared[T]` adds the guard that orders the writes.

### Where the value lives

A `Shared[T]` holds its value by handle, in the run's one heap. `update(f)` and `read(f)` run `f` in
the caller's task, on the live value, while the task holds the box's guard:

```chezzi fragment
s := Shared(Table(keys, 0))            # keys: 100000 items
s.update(fn(t): hit(t))                # hit: t.hits += 1; return t   -- in place, no copy
n := s.read(fn(t): t.hits)             # f's result, no copy
```

**The closure is an ordinary call in the caller's task.** Its captures are the caller's bindings, so a
write to one lands (Go: a closure under `mu.Lock()`). It reads and writes the run's one copy of each
module global (M3.1). A closure that stores a global or a capture into the state (`s.update(fn(_):
G)`) makes the state that object; store `G.copy()` to keep the box's own value. A closure may block
(a channel wait, a sleep): the guard belongs to the task and stays with it, and every other user of
the box waits.

**Re-entry and faults.**

- `get` / `read` / `set` / `update` of a `Shared` from inside that box's own `update` or `read`
  closure blocks on the guard its own task holds, as Go's `Lock` inside `Lock` does. So does a lock
  cycle (two tasks that take two boxes in opposite order). There is no fault of its own: once every
  task is blocked, the run's one deadlock check ends it with `deadlock: every task is blocked`, each
  task listed as `waiting for the Shared guard` at its inner call; exit status 1, and no `recover`
  catches it (Go: `fatal error: all goroutines are asleep - deadlock!`). If another task still runs,
  the run hangs, as in Go. A `print` of the box takes no guard (Go's `fmt` takes no lock): it shows
  the box's value as it is.
- A fault inside the closure is raised in the caller, `recover` catches it, the box keeps serving
  and the state is what the closure left.
- In `chezzi test`, a guard held by a task of a test that deadlocked is released cut when that test's
  tasks are dropped: a cut box refuses every later acquire for the rest of the run (Go: a `Mutex`
  nobody unlocks blocks every later `Lock`).
- A slow closure blocks every user of the box and holds its worker (the Elixir `Agent` warning
  applies: keep it short). A child of a `parallel` inside the closure that reads or writes the
  **same** box can never be served (the closure holds the box until the nursery joins), so the run
  stops with a `deadlock` that lists the child as `waiting for the Shared guard` at its own `get`; it
  does not hang. Pass
  the child the value it needs instead of the box.
- A task's open nurseries stay its own inside a box closure: when a child of an enclosing `parallel`
  faults, an owner that waits inside the closure is cut there, and a `recover` inside the closure
  does not catch the child's fault. A `parallel` opened inside the closure joins the scheduler of the
  task's enclosing `parallel`, so a nursery deadlock there is reported the same way
  (`deadlock: every task is blocked`, then each task, exit 1).
- A reader of a `RwShared` whose writer is blocked for good is listed as `waiting for the RwShared
  guard` at its own `read` / `get`, as a `Shared` user is.

`Shared.read(f)` runs `f` on the live value, so a mutation `f` makes persists. `RwShared` (§6f) is the
same one-value box behind a read-write guard.

**When to pick which box.**

| | `Shared[T]` | `RwShared[T]` |
|---|---|---|
| lock | one user at a time | many readers or one writer |
| `update` / `write` | closure runs on the live value, in place | the same, exclusive |
| `read(f)` | `f` runs on the live value under the guard; readers queue | `f` runs on the live value under the read guard; readers run in parallel; a `write` inside it blocks for good (a deadlock) |
| `get()` | the live value, by handle | the live value, by handle |
| pick it when | you mostly write, or read a small part of a big value (`read`) | reads dominate and readers must not queue |

**Display rule.** `print` and interpolation of a `Shared` / `RwShared` / `Atomic` render what
the box holds structurally, with no user `str` hook: `"{Shared(P(1))}"` is `Shared(P(x=1))` even when
`P` defines `str`. A box that holds itself, directly or through a container or a struct, prints the
cycle marker like any other container cycle:

```
b: Shared[N?] = Shared(None)
n := N(1, b)
b.set(?n)
print(n)        # N(id=1, box=Shared(N(id=1, box=Shared(...))))
```

The renderer takes no lock and no guard: it reads the box's one slot and renders that value, as
Go's `fmt` reads a struct's fields. A box that holds one list twice renders it twice
(`Shared([[1], [1]])`, as CPython prints `[[1], [1]]`). A fault message renders a box the same way,
so it never waits for a box that another task holds.

---

## 6b. `Atomic[T]` — the cross-task atomic box

`Atomic[T]` is `Shared[T]`'s sibling for **atomic operation primitives** (compare-and-swap, exchange,
fetch-add) rather than `Shared`'s closure-based `update`. Same shape: one box, many tasks, each with
the box by handle; the box holds the value itself, so `store` and `load` copy one word
under a lock and every task shares the stored object (Go `atomic.Value`); constructed value-first (`Atomic(v)`,
`T` inferred — an optional `Atomic[T](v)` turbofish pins it and is checked against the value). Generic
over any `T`; the arithmetic methods are restricted to numeric `T`.

```chezzi
import Atomic from std.concurrency

a := Atomic(0)
parallel {
    for _ in 0..100 {
        spawn bump(a)
    }
}
print(a.load())            # 100 — every add is atomic, no lost update

fn bump(a: Atomic[int]) {
    a.add(1)
}
```

| Method | Signature | Notes |
|--------|-----------|-------|
| `load`     | `load(self) -> T` | read out |
| `store`    | `store(self, v: T)` | overwrite |
| `exchange` | `exchange(self, v: T) -> T` | swap; returns the **old** value |
| `cas`      | `cas(self, expected: T, new: T) -> bool` | compare-and-swap; swaps iff the box equals `expected`; returns whether it did |
| `add`      | `add(self, x: T) -> T` | numeric `T` only; returns the **new** value |
| `sub`      | `sub(self, x: T) -> T` | numeric `T` only; returns the **new** value |

`add`/`sub` use the language's checked integer arithmetic (an overflow faults, exactly like `+`/`-`)
and plain float arithmetic. Each method is a single lock-op-unlock, so the read-modify-write is atomic
across threads with no separate update lock. Reach for `Atomic` when a counter/flag/CAS-loop is
clearer than `update(closure)`; reach for `Shared` when the update is an arbitrary transformation.

**`cas` compares *structurally* — it never calls a user `eq`.** The compare happens under the value's
lock, and re-entering user code there could deadlock. So that `a == b` and `atom.cas(a, …)` never
disagree, the checker rejects a payload type that **reaches** a user `eq`:

- its own: `Atomic[K] payload defines its own 'eq' …`;
- one on any element, entry, tuple slot, struct field or enum payload the structural compare would
  recurse into: `Atomic[List[K]] payload reaches 'K', which defines its own 'eq' …`.

Use `Shared[K]`, which has no `cas`. "Defines its own `eq`" means the type has the `Eq` hook: a method
named `eq` that is static, misnames its parameter or returns another type is an ordinary method, `==`
on that type stays structural, and the type is a legal payload.

**A type parameter as the payload must carry the sealed bound `StructuralEq`.**
`fn mk[T](v: T) -> Atomic[T]` is rejected
(`Atomic[T] payload 'T' must carry the bound StructuralEq (import it from std.concurrency)`), and so is
`Atomic(v)` on a `v: T` inside a generic body. Write `fn mk[T: StructuralEq](v: T) -> Atomic[T]`;
each call then checks its own `T`, and `mk(K(1))` for a `K` with the `eq` hook reports
`type K does not satisfy StructuralEq (it has the 'eq' hook)`. `StructuralEq` is declared in
`std/concurrency.chz` and imported like any member: `import Atomic, StructuralEq from std.concurrency`,
or `concurrency.StructuralEq` after `import std.concurrency`. Without it the bound reports
``unknown name 'StructuralEq' in bound on 'T'; import it from std.concurrency (`import StructuralEq from std.concurrency`)``.
A module's own `protocol StructuralEq` is its own protocol. No type can implement the bound: the
checker answers it from the payload's shape. No checker walk can see through a protocol existential
payload, so the VM also switches the `eq` hook off for the compare.

**`cas` compares as `==` does, a `fn` value included** (wave 24 F4, owner 2026-11-14). A function
value compares by identity everywhere (CPython functions, Rust fn pointers): the same fn read twice is
equal, two closures made by two calls are not. So `Atomic[fn() -> int]`, a struct field or `List`
element of `fn` type, and a generic `fn f[T](a: Atomic[T], …)` are legal `cas` payloads, and
`a.cas(a.load(), f)` swaps. A named fn, a builtin fn (`ord`, compared by name), a std native fn
(`math.sqrt`) and an `extern` fn answer as `==` does. (Go's `atomic.Value.CompareAndSwap` panics on a
func; Chezzi follows its own `==`.)

- A handle payload (`Atomic(ch)`) compares by its core, so `cas(a.load(), …)` on it succeeds.
- An iterator or a generator payload compares by its object, as `==` does (Go: a pointer compares by
  address): `load()` returns the stored one, so `cas(a.load(), …)` on it succeeds, and `cas` with
  another iterator answers `false`.

### `AtomicInt` — the monomorphic **lock-free** int atomic

`AtomicInt` is `Atomic[T]`'s monomorphic-int sibling. It is statically `int`, so it is backed by a
lock-free `std::sync::atomic::AtomicI64` — no `Mutex`, no runtime type-sniffing — like Rust's
`AtomicI64`, Java's `AtomicInteger`, or Go's `atomic.Int64`. A `std.concurrency` member like
`Atomic`; constructed `AtomicInt(v)` with one int arg. The method surface is `Atomic`'s, all
int-typed, and `add`/`sub` are **always** available:

```chezzi
import AtomicInt from std.concurrency
a := AtomicInt(0)
fn main() {
    parallel {
        for _ in 0..8 {
            spawn {
                for _ in 0..100000 {
                    a.add(1)
                }
            }
        }
    }
    print(a.load())            # 800000 — lock-free, no lost update
}
main()
```

| Method | Signature | Notes |
|--------|-----------|-------|
| `load`     | `load(self) -> int` | read out |
| `store`    | `store(self, v: int)` | overwrite |
| `exchange` | `exchange(self, v: int) -> int` | swap; returns the **old** value |
| `cas`      | `cas(self, expected: int, new: int) -> bool` | compare-and-swap; swaps iff the box equals `expected` |
| `add`      | `add(self, x: int) -> int` | returns the **new** value; overflow **faults** |
| `sub`      | `sub(self, x: int) -> int` | returns the **new** value; overflow **faults** |

Every op uses `SeqCst` ordering (the same sequential consistency `Atomic`'s Mutex gives).
`add`/`sub` keep the i64-overflow fault via a checked `compare_exchange` CAS-loop (not a
silently-wrapping `fetch_add`). Reach for `AtomicInt` over `Atomic(0)` for a hot int counter/flag
under contention — it measured **~2.7× faster** than the Mutex-backed `Atomic` on an 8-way counter; uncontended it is a wash.

---

## 6f. `RwShared[T]` — the cross-task read-write box

`RwShared[T]` is `Shared[T]`'s read-write counterpart: **MANY concurrent readers OR one exclusive
writer**. Same shape as `Shared` — one box, many tasks, each with the box by handle; constructed
value-first (`RwShared(v)`: `T` comes from the value, or from the declared type as in
`x: RwShared[Error] = RwShared(E1("a"))`; `Shared` and `Atomic` are the same — an optional `RwShared[T](v)` turbofish pins it and is
checked against the value) — but the lock is a `RwLock` instead of a `Mutex`. **Reach for `RwShared`
over `Shared` when reads dominate** (a shared config/registry/map read on every request): read guards
don't exclude each other. Reach for `Shared` when access is write-heavy (one lock is simpler).

```chezzi
import RwShared from std.concurrency

fn put(r: RwShared[Map[str, int]], k: str, v: int) {
    r.write(fn(m): m.merge({k: v}))      # exclusive write lock
}

fn total(r: RwShared[Map[str, int]]) -> int {
    return r.read(fn(m): m.values().sum())  # shared read lock (concurrent with other readers)
}
```

| Method | Signature | Notes |
|--------|-----------|-------|
| `get`   | `get(self) -> T` | shared read guard; the live value, by handle (== `read(identity)`); write it only inside `write` |
| `set`   | `set(self, v: T)` | exclusive write guard; overwrite |
| `read`  | `read(self, f: fn(T) -> R) -> R` | **shared** read guard: run `f` against the current value, return `f`'s result; **no** write-back. Many `read`s run concurrently |
| `write` | `write(self, f: fn(T) -> T)` | **exclusive** write guard: `Shared.update` under the write lock — read-modify-write, store `f`'s return |

`write`'s read-modify-write is atomic across threads, exactly like `Shared.update`: the whole
`write`/`set` is serialised by the box's **update guard** (a process-wide wait-for graph, not a bare
lock), so concurrent writers can't lose each other's updates — a `set` racing an in-flight `write`
**blocks** behind the guard and lands; it is never silently overwritten.

**Where the value lives.** As with `Shared`, the box holds one value by handle (Go `sync.RWMutex`).
`write(f)` runs `f` in the caller's task on the live value, under the write guard; the closure rule of
§6 applies, and a fault inside `f` leaves the value as `f` left it. A reader (`get`, `read`, a
collection read) takes the read guard; `read`'s closure, and a key's `eq`, run on the live value under
it, so readers run in parallel and a mutation inside a `read` closure reaches the box (a race with the
other readers is the user's bug). A reader waits while a writer holds the box, or waits for it (Go
writer preference: a writer counts as waiting from its first failed acquire to its take, so no
reader slips in at the handoff). A write release admits every reader that waited during the write,
ahead of the writers that wait too (Go `sync.RWMutex.Unlock`), so back-to-back writers cannot
starve a reader. A nested `read` by a reader is granted while no writer waits; with
a writer waiting for the outer read it blocks behind that writer, as Go's recursive `RLock` does. A
`print` takes no guard. The fast path is one atomic operation on the box's lock word.

> **Re-locks block (same class as `Shared.update`):** a closure passed to `write` (or `set`) that
> re-acquires the **same** `RwShared`'s guard (`write`, `set`, `get` or `read` inside `write`)
> blocks on its own task's guard, as Go's `Lock` in `Lock` does. So do `write` or `set` nested in the
> same task's **`read`** (Go `RLock(); Lock()`), `get` / `read` nested in `read` past a waiting
> writer, and a cross-box cycle (two boxes each written from inside the other's closure). None of
> them is a fault of its own: once every task is blocked, the run's one deadlock check lists each
> blocked task as `waiting for the RwShared guard` (or `the Shared guard`) at its inner call. Two
> tasks that merely contend for different boxes are not a cycle and complete normally.

> **A guard wait in a task parks, as a goroutine's `sync.Mutex` wait does.** A contended
> `set`/`update`/`write` in a spawned task or a pool job retries for a few microseconds, then
> parks the task: no OS thread per waiter, and a task that holds the guard can be preempted. `main`
> waits in place on its own thread. Details:
> [`concurrency-runtime.md`](../../design/concurrency-runtime.md#guard-waits).

### Fan out big shared data — use a collection

`get`/`read` hand out the live value (M3.3), so a reader that walks it outside the guard races the
writers. `RwShared[T]` itself has exactly four methods for every `T` — `get`, `set`, `read`, `write`
— so for a shared **container** use a collection from `std.concurrency.collection`:

| collection | methods |
|---|---|
| `ConcurrentList[E]` | `len`/`at`/`slice`/`for_each`/`fold`/`push` |
| `ConcurrentMap[K, V]` | `get`/`contains`/`len`/`for_each_entry`/`fold_entries`/`insert`/`remove`/`get_or_insert` |
| `ConcurrentSet[E]` | `contains`/`len`/`for_each`/`fold`/`insert`/`remove` |
| `ConcurrentCounter[K]` | `increment`/`add`/`count`/`total` |

The container is the box's one live `List` / `Map` / `Set`. The single-entry readers (`len`, `at`,
`slice`, `get`, `contains`) take the read guard and return elements by handle. The writers (`push`,
`insert`, `remove`, `get_or_insert`) are the plain container operation under the write guard; they
store their arguments by handle. `get`/`contains`, `insert` and `get_or_insert` are O(1) expected.

**The walk rule.** `for_each`, `fold`, `for_each_entry` and `fold_entries` take a shallow copy of the
collection under the read guard (`inner.read(fn(c): c.copy())`) and loop over the copy with no guard
held. A walk therefore visits **exactly the entries present when it starts, each once**, whatever the
callback or another task removes or adds meanwhile, and the callback may call any method of the
collection it walks. The elements are the live ones, by handle. To reduce a big container without
the shallow copy, reduce inside `xs.inner.read(..)`.

```chezzi
import ConcurrentList, ConcurrentMap from std.concurrency.collection
import RwShared from std.concurrency

# Each spawned worker reduces its own view of the SAME shared container — no per-worker copy of the inner.
fn sum_shard(xs: ConcurrentList[int]) -> int {
    return xs.fold(0, fn(a: int, x: int) -> int: a + x)   # one shallow copy of the list, then a loop
}

fn sum_values(m: ConcurrentMap[str, int]) -> int {
    return m.fold_entries(0, fn(a: int, k: str, v: int) -> int: a + v)   # per-entry reduce over a shared map
}

big := ConcurrentList(RwShared(List.from_iter(0..1000000)))   # wrap existing data; `big.inner` is the box
```

Reduce into a **different** box — an `AtomicInt` counter or a local accumulator — which is the
fan-out pattern anyway. Calling a container method on the box itself (`r.fold(...)`, `r.at(i)`) is a
checker "no method" error whose help line names the collection
(`use ConcurrentMap from std.concurrency.collection`).

> **GC cost of holding a big container in a box.** M3.2 / M3.3: a box and a channel hold one word
> per value, so a store is O(1) and the collector traces the value like any other heap value.

**The collections — `std.concurrency.collection`.** A raw `RwShared[Map[...]]` box is the primitive
for a shared table, but the `read`/`write` closures are verbose and the *compound* mutations
(insert-if-absent, increment a count) must be done inside a **single** `write` lock or they race. The
pure-Chezzi `std.concurrency.collection` module bakes the single-lock idiom into four generic
structs — **`ConcurrentList[E]`**, **`ConcurrentMap[K, V]`**, **`ConcurrentSet[E]`** and
**`ConcurrentCounter[K]`** — each over one `RwShared` box (`c.inner`), built with `X.new()` or
`X(RwShared(data))`. A task gets the wrapper struct by handle, like
every value (M3.4), so the wrappers keep the cross-task sharing; `get`/`len`/`count`/`snapshot` are
concurrent reads and `insert`/`push`/`add`/`increment`/`get_or_insert` are exclusive writes (the compound
ones atomic in one lock). See
`chezzi docs std.concurrency.collection` and `tests/golden/concurrency/concurrent_collection.chz`.

## 6c. `timer(ms)` — the one-shot timeout channel

`timer(ms)` returns a `Channel[()]` that becomes ready (`recv()` → `?()`) once `ms` milliseconds have
elapsed. It is the **composable timeout primitive**: instead of a bespoke timeout argument on `recv`, a
timeout is another channel you can receive from — and race against real channels in a `wait`
([§6d](#6d-wait--racing-multiple-channel-receives)).

`timer` is an ordinary `std.time` function: `time.timer(ms)` after `import std.time`, or
`import timer from std.time` (an alias works, and `f := time.timer` is a function value). It is not a type: `x: time.timer`
is `module 'time' has no type 'timer'`.

```chezzi
import timer from std.time
t := timer(500)
print(t.recv())            # () — blocks ~500ms; recv gives `?()`, which prints as `()`
```

It is **level-triggered**: any `recv` at or after the deadline yields `?()` (the typical use recvs it
once). Delivery is handled at `recv` time, in the receiver's own engine, so a `timer` created at the top
level can be `recv`'d inside a spawned task. A fiber receiver parks and a background job (on the
netpoller timer thread) `send`s `()` at the deadline, accounted so it can't trip a false deadlock. A timer keeps the run
awake only while a task waits on it, as in Go 1.23: after a `wait` whose other arm won, the pending
timer does not hide a later deadlock (`deadlock: every task is blocked` at once). Every waiter is a
fiber (`main`, a task, a pool job), so a live timer arm is one more bucket of its park, and a
sibling value that arrives first wins.

---

## 6d. `wait` — racing multiple channel receives

`wait` is Chezzi's `select`: block until **whichever of several channels is ready first**, run that
arm. Both directions are supported — **recv-arms** (`r := ch.recv()`, bind what `ch.recv()` returns,
`T!RecvError`) and
**send-arms** (`ch.send(v)`, no `:=`/`=`, run the body once the send goes through). A send-arm is ready
when the channel can accept the value: a **bounded** channel with a free slot, an **unbounded** channel
(always), or a **closed** channel — a send-arm on a closed channel is *selected and faults*
`"send on a closed channel"` (Go's panic-on-send-to-closed), never skipped. Combined with `timer`,
`wait` subsumes a bounded-wait `recv` (`ch.recv_timeout(500)` ≡ a `wait` over `ch` and `timer(500)`),
which is why no separate `recv_timeout` exists. See `examples/concurrency/wait_select.chz` and
`tests/golden/concurrency/wait_send.chz`.

```chezzi fragment
fn step(orders: Channel[Order], cancels: Channel[str], outbox: Channel[Msg], next: Msg) -> !RecvError {
    wait {
        r := orders.recv():        handle(r?)       # recv-arm: arm-local `r: Order!RecvError`; `?` passes a close up
        last = cancels.recv() { n += 1 }           # `=` assigns an existing outer `last: str!RecvError` instead
        outbox.send(next) { sent += 1 }        # SEND-arm: fires once `outbox` can accept `next`; binds nothing
        _ := timer(500).recv():    on_timeout()     # `_` discards; a timer arm is just a recv
        else:                      poll_miss()      # optional, non-blocking; if no arm is ready, run this
    }
}
```

**A recv-arm binds what `recv` returns, `T!RecvError`.** `?v` is a received value; `!RecvError` means
the channel is closed and drained. A closed channel's arm is **ready**: it is picked like any ready arm
(the first ready arm in source order) and binds `!RecvError`. Buffered values drain first.

```chezzi
c := Channel[int](1)
c.send(5)
c.close()
idle := Channel[int](0)
for _ in 0..2 {
    wait {
        r := c.recv() {
            match r {
                ?v: print("got", v)          # got 5 — the buffered value first
                !e: print(e.error())       # receiving on a closed channel
            }
        }
        _ := idle.recv(): print("idle")      # never: the closed arm above is ready
    }
}
```

This is Go's rule (`select` picks `case v, ok := <-closed:` with zero and `false`) and crossbeam's
(`select!` gives a `RecvError`). A `wait` whose recv channels are all closed does not fault: it
takes the first one.

**A closed arm in a loop fires on every pass**, as in Go: nothing makes a closed channel un-ready. To
stop taking it, switch the arm off with a guard (see **Guards**) — Go sets the channel to `nil`:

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

**Selection is deterministic SOURCE ORDER** (first ready arm wins, recv OR send), **not** Go's
uniform-random `select` fairness. This is a deliberate divergence from Go: a `wait` over
already-ready arms gives the same answer on every run and at every worker count, which makes a
`wait`-using program goldenable. All arm channel handles and send values are evaluated **once**,
top to bottom, on entry (Go's rule). `else` runs only if **no** arm is ready — so a `wait`
containing an unbounded or closed send-arm, or a closed recv-arm, never blocks (that arm is always
ready).

**Surface & grammar.** A compound statement (sibling to `match`/`parallel`):
`wait { <arm>+ }`, one arm per line. An arm is a head, then `: <expr>` or `{ … }`. A head is one of:

- a **recv-arm** `<target> ( ":=" | "=" ) <chanExpr> ".recv()"` — the RHS **must** be a
  `.recv()` on an expression of type `Channel[T]` (a non-`.recv()` RHS like `v := f()` is a parse
  error). The `<chanExpr>` can be any expression (`ch`, `chans[i]`, `get_chan()`, `timer(500)`),
  evaluated **once**. The target is `:=` (a fresh arm-scoped binding), `=` (assign an existing outer
  lvalue of type `T!RecvError` — arm bodies are lexical sub-scopes, not closures, so outer mutation
  is normal), or `_` (discard). A tuple target (`a, (b, c) := ch.recv()`) is a parse error, since a `T!RecvError` is
  not a tuple: bind the result, then unpack it in the body (`r := ch.recv()`, then `a, (b, c) := r?`).
- a **send-arm** — a *bare* `<chanExpr> ".send(" <value> ")"` (no `:=`/`=`), with
  `chan: Channel[T]`, `value: T`. A send-arm binds nothing.
- `else` — optional, at most one, and must be **last**.

The **parser** decides an arm's shape, one error per malformation for both directions:
`` `recv` in a wait arm takes no arguments `` / `` `send` in a wait arm takes one argument ``, and any
other head (`try_recv`, `try_send`, an arbitrary call or value) is
``a wait arm must be a recv (`v := ch.recv()`), a send (`ch.send(v)`), or `else` ``. The
**checker** decides that the channel is a `Channel`, for both directions:
`a wait arm must recv from or send to a Channel, found Box` (a user type with a `recv`/`send` method
is not a channel).

**Guards.** A recv-arm or send-arm may end its head with `if <guard>` —
`j := jobs.recv() if not paused`, `n = c.recv() if ok`, `_ := c.recv() if g`,
`out.send(v) if ready`. `else` takes no guard (`else if c` is a parse error). A false guard switches
the arm **off** for this `wait`, the way Go switches a `select` case off with a `nil` channel; the
rule is tokio `select!`'s precondition (`, if cond`) and Ada's `when` guard.

- The guard is a `bool` (`wait guard must be bool` otherwise). It is checked before the arm binds, so
  it cannot see the arm's own binding (`j := c.recv() if j > 0` is `unknown name 'j'`).
- Guards run **once** on entry, top to bottom, interleaved with the operands: arm 1's guard, then
  (only if true) arm 1's channel and value, then arm 2's guard, and so on. An off arm's channel and
  value expressions do not run.
- An off arm is never ready, even when its channel is closed: a guard is how a loop stops taking a
  closed arm.
- With every arm off: an `else` runs; with no `else`, the `wait` faults at once, before any park,
  `"wait: every arm is off (its guard is false) and there is no else"` — guards are not re-checked,
  so nothing could ever finish it (tokio panics here too). The fault is recoverable.

```chezzi fragment
paused := false
while true {
    wait {
        j := jobs.recv() if not paused: run(j?)      # in a fn that returns `!RecvError`
        p := ctl.recv() { paused = p? }
    }
}
```

**`break` and `continue` in an arm** act on the enclosing loop, as in Rust's `select!`: a `wait` is
not a loop, so `while true { wait { _ := c.recv() { break } } }` leaves the `while`. With no enclosing loop,
`break` is the `break outside loop` type error. Go's `break` in a `select` case leaves only the
`select`, so a Go port drops a `break` that ends a case.

**Type-check.** A recv-arm's `chanExpr: Channel[T]` → the target binds/assigns `T!RecvError`, the
type `chanExpr.recv()` returns (use `?`, `match` or `_ :=` on it, as on a bare `recv`); a send-arm's
`chan: Channel[T]` → its `value` must be assignable to `T` (same check as a plain `ch.send(v)`). `wait`
is **not** exhaustive (it's a runtime race, not a type match); ≥1 recv or send arm is required.

**Runtime semantics.**

1. Evaluate each arm's guard, then (if it is true) its channel handle (and, for a send-arm, its
   value) once, in source order. A false guard switches the arm off (see **Guards**).
2. Poll arms in **source order**: the first **ready** arm wins. A recv-arm is ready with a queued
   value → pop, bind `?v`, run its block. A send-arm is ready when the channel can accept the value
   (bounded-with-space / unbounded / closed) → enqueue (or, if closed, *fault*
   `"send on a closed channel"`), run its block, bind nothing.
3. A **closed + drained** channel's *recv*-arm is **ready** → bind `!RecvError`, run its block (Go's
   `select` takes `<-closed`). A closed *send*-arm is ready too, and *faults* (Go's
   panic-on-send-to-closed). An off arm is never ready; with every arm off and no `else` it faults
   `"wait: every arm is off (its guard is false) and there is no else"`.
4. If no arm is ready: with an `else`, run it (non-blocking); otherwise **block** — park on *all* live
   arm channels and re-poll on the first wake. A recv-arm wakes on a **sender** or a **close**; a
   bounded send-arm wakes on a **receiver** freeing a slot.

**Where a blocking `wait` waits.** The mode depends on the waiter (full table:
[05-blocking-tasks.md](05-blocking-tasks.md#blocking-context-table)):

| waiter | untimed `wait` | `wait` with a live timer arm |
|---|---|---|
| a fiber (`main`, a spawned task, a pool job), inside any callback that runs as a frame too (a `Shared.update` closure, a list HOF, a hook or a nested `==`/`str`/`<` walk, a sort comparator, a generator, a `json.decode` default, a `defer` drain) | parks on every arm's channel | parks; the timer is one more bucket |
| a fiber under a host frame (an FFI callback, a hook reached from a map/set probe) | demotes and blocks in place | demotes; the deadline bounds the wait |

- A value that arrives before the deadline wins the wait; the deadline wins only if nothing else did.
- A send-arm that cannot move its value under a host frame demotes and blocks on its offer, as Go
  blocks — like a plain full `send` there.
- A wait in place stays awake in the run's deadlock count, so a `wait` under a host frame that
  nothing can satisfy hangs (a deliberate difference from Go, see
  [05-blocking-tasks.md](05-blocking-tasks.md#blocking-context-table)).

Implementation notes (`Op::WaitPoll`, the multi-channel park, the timer arm):
[`concurrency-runtime.md`](../../design/concurrency-runtime.md#wait-implementation).
