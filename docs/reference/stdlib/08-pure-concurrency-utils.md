### `std.concurrency.collection` — thread-safe collections over `RwShared`
Pure-Chezzi generic structs, each wrapping one `RwShared` box (many concurrent readers **or** one
exclusive writer): **`ConcurrentList[E]`**, **`ConcurrentMap[K, V]`**, **`ConcurrentSet[E]`**,
**`ConcurrentCounter[K]`**. They are the user-facing surface of a shared container: the box itself has
only `get`/`set`/`read`/`write`, and the per-entry primitives these methods call are `_` names internal
to std. `import std.concurrency.collection` (or `as col`), or
`import ConcurrentList from std.concurrency.collection`. The dotted path resolves to
`std/concurrency/collection.chz` (a nested std module, with no special-casing).

**Why over raw `RwShared`:** raw `read`/`write` closures are verbose, a walk of `get()`'s live value
races the writers, and the **compound** mutations (insert-if-absent, increment a count) MUST happen
inside a **single** `write` lock or they race. The collections' keyed reads and writes touch ONE entry
and build in the correct single-lock idiom. A walk (`for_each_entry`, `fold_entries`) takes one
shallow copy under the read guard.

**Sharing:** a task gets the wrapper struct by handle, like every value (M3.4), so the parent sees a
spawned task's mutation after the join.

**Construction:** call the static `new()` with the type arguments (**`ConcurrentList[int].new()`**,
**`ConcurrentMap[str, int].new()`**, **`ConcurrentSet[int].new()`**, **`ConcurrentCounter[str].new()`**)
or let an annotation give them (`m: ConcurrentMap[str, int] = ConcurrentMap.new()`). To wrap existing
data use the field constructor over a box: `ConcurrentList(RwShared(xs))`, `ConcurrentMap(RwShared({}))`;
`c.inner` is the box, so `c.inner.get()` returns the live value and `c.inner.set(v)` /
`c.inner.write(f)` replace it. With an empty literal and no annotation, `K`/`V` are open: a local
binding takes them from a later use in its scope (`c.push(x)`, `c[k] = v`) and errors at its binding
line at scope end if unresolved (``cannot infer the type arguments of `c` ``); at module level the
binding errors on that line. Prefer `new()`. A use-site `RwShared({})`
means user code also imports `RwShared` from `std.concurrency` (`import RwShared from std.concurrency`);
`import std.concurrency.collection` binds only that submodule.

**Reentrancy:** like raw `RwShared`, a `write` closure that re-enters the **same** box's update guard
is a fatal DEADLOCK (exit status 1, no `recover:` catches it) instead of hanging or losing the inner write. Every collection method is flat (no nested
locking), so user code hits this only if it calls a writer from inside another writer's closure over
the same box. The looping readers (`for_each`, `fold`, `for_each_entry`, `fold_entries`) never hold the
lock across the callback, so a callback may read or write the same collection; the walk is not one
atomic snapshot.

**`ConcurrentList[E]`**: thread-safe list over `RwShared[List[E]]`.

| member | signature | concurrency / semantics |
| --- | --- | --- |
| `.push(item)` | `(E) -> None` | **write guard**. Appends `item` by handle; a plain list push on the box's live list. |
| `.len()` | `() -> int` | **concurrent read**. |
| `.at(i)` | `(int) -> E?` | **concurrent read**, constant time. Out of range is `None`, never a fault; a negative `i` counts from the end, as `xs[i]`. |
| `.slice(r)` / `c[a..b]` | `(Range) -> List[E]` | **concurrent read**; a new list of the elements (by handle) the `Range` selects, resolved as `xs[r]` resolves it on a `List` (negative bound, inclusive end, clamping, step). |
| `.for_each(f)` | `(fn(E) -> R) -> None` | Calls `f` once per element, in order, one element in the caller's heap at a time. |
| `.fold(init, f)` | `(R, fn(R, E) -> R) -> R` | Reduces in order; `R` is inferred from `init`. |
| `.snapshot()` | `() -> List[E]` | **concurrent read** returning a shallow **copy** of the whole list (the elements by handle). |

**`ConcurrentMap[K: Hashable, V]`**: thread-safe map over `RwShared[Map[K, V]]`. No method copies
the whole map except `snapshot`. `get`/`contains`/`len`/`snapshot` are **concurrent reads**;
`set`/`remove`/`get_or_insert` are single-entry writers under the box's **one update guard**. Lookups
and inserts are O(1) expected (the stored map keeps the heap map's hash index). `remove` is O(n), as
`Map.remove`.

| member | signature | concurrency / semantics |
| --- | --- | --- |
| `.get(key)` | `(K) -> V?` | **concurrent read**. `?v` / `None`. |
| `.insert(key, val)` | `(K, V) -> V?` | **update guard**. Insert or overwrite; returns the replaced value, or `None` for a new key. An overwrite keeps the stored key, as `d[k] = v`. A bare statement warns; write `_ := m.insert(k, v)`. |
| `.remove(key)` | `(K) -> V?` | **update guard**. Returns the removed value, or `None` if absent. A bare statement warns; write `_ := m.remove(k)`. |
| `.contains(key)` | `(K) -> bool` | **concurrent read**. |
| `.len()` | `() -> int` | **concurrent read**. |
| `.get_or_insert(key, default)` | `(K, V) -> V` | **COMPOUND-ATOMIC**: the probe and the insert run under ONE update guard with no user closure, so a concurrent `remove` cannot slip between them. Returns the existing value, or `default` if it was absent. |
| `.for_each_entry(f)` | `(fn(K, V) -> R) -> None` | Calls `f` once per entry present when the walk starts. The walk copies the whole map once (one snapshot), so a change `f` makes is not visited. |
| `.fold_entries(init, f)` | `(R, fn(R, K, V) -> R) -> R` | Reduces the entries; `R` is inferred from `init`. |
| `.snapshot()` | `() -> Map[K, V]` | **concurrent read** returning a shallow **copy**: later inserts and removes do not change it; its values are the live ones. |

**`ConcurrentSet[E: Hashable]`**: thread-safe set over `RwShared[Set[E]]`.

| member | signature | concurrency / semantics |
| --- | --- | --- |
| `.insert(item)` | `(E) -> bool` | **write guard**. Inserts one element without copying the set; `true` when new, `false` if present. O(1) expected. |
| `.remove(item)` | `(E) -> bool` | **update guard**. `true` when the element was present. O(n), as `Set.remove`. |
| `.contains(item)` | `(E) -> bool` | **concurrent read**, O(1) expected. |
| `.len()` | `() -> int` | **concurrent read**. |
| `.for_each(f)` | `(fn(E) -> R) -> None` | Calls `f` once per element, in insertion order. |
| `.fold(init, f)` | `(R, fn(R, E) -> R) -> R` | Reduces in insertion order; `R` is inferred from `init`. |
| `.snapshot()` | `() -> Set[E]` | **concurrent read** returning a shallow **copy** of the whole set. |

A writer called from a user `hash`/`eq` that re-enters the same box blocks for good on its own guard,
as in `write`: each writer takes the update guard that `set`/`write` take. A hook run inside a map/set
probe waits in place, which counts awake, so that run hangs instead of reporting the deadlock
(`gaps.md` W23-1).

**`ConcurrentCounter[K: Hashable]`**: thread-safe frequency table over `RwShared[Map[K, int]]`.
`count`/`total` are **concurrent reads**; `increment`/`add` take the **exclusive write lock** and do
their read-modify-write inside **one** closure, so N tasks that each increment the same key produce an
**exact** final count (no lost updates).

| member | signature | concurrency / semantics |
| --- | --- | --- |
| `.increment(key)` | `(K) -> None` | **exclusive write**, atomic RMW `+1` (created at 1 if absent). |
| `.add(key, n)` | `(K, int) -> None` | **exclusive write**, atomic RMW `+n` (`n` may be negative; created at `n` if absent). |
| `.count(key)` | `(K) -> int` | **concurrent read**, **0 if absent**. |
| `.total()` | `() -> int` | **concurrent read**, sum of all counts. |

**Not provided:** a concurrent **queue** is `Channel[T]`; an **atomic scalar** is `Atomic`. There is no
`ConcurrentQueue`.

### `std.concurrency.sync` — `Once`, `Semaphore`, `Event`, `Ticker`
`import std.concurrency.sync` (or `as sync`), then `sync.Once[T].new(...)`, `sync.Semaphore.new(n)`,
`sync.Event.new()`, `sync.Ticker.new(ms)`. Pure Chezzi over `Shared`, `Channel` and `time.timer`; no
runtime support. Sharing is by handle, so a wrapper made in the parent is the same one in a spawned
task or a pool job.

| item | signature | semantics |
| --- | --- | --- |
| `Once[T].new` | `(f: fn() -> T) -> Once[T]` | The initializer for `get`. |
| `Once.get` | `() -> T` | Run `f` on the first call and memoize; every later call returns the same value. `f` runs under the box's guard, so a slow initializer blocks other callers. A fault leaves the state empty, so a later `get` retries. Re-entering the same `Once` inside `f` is a fatal deadlock. |
| `Semaphore.new` | `(n: int) -> Semaphore` | `n` permits; `n < 0` faults. `n == 0` is legal but every `acquire` blocks until a `release`. |
| `Semaphore.acquire` / `try_acquire` / `release` | `() -> None` / `() -> bool` / `() -> None` | Take a permit (blocking), take one if free, return one. `try_acquire` never blocks. |
| `Semaphore.with` | `[R](f: fn() -> R) -> R` | Acquire, run `f`, release on every exit (`defer`), a fault included. |
| `Event.new` | `() -> Event` | A resettable signal. |
| `Event.set` / `clear` / `is_set` | `() -> None` / `() -> None` / `() -> bool` | Wake every current waiter and remember the set state / clear it / read it. A waiter already woken by `set` still returns after a later `clear`. |
| `Event.wait_until_set` | `() -> None` | Block until set or already set. Named `wait_until_set`, not `wait`: `wait` is a keyword. A `set` racing the call is not lost. |
| `Ticker.new` | `(ms: int) -> Ticker` | A daemon that ticks every `ms`; `ms <= 0` faults. |
| `Ticker.tick` | `() -> bool` | Block for the next tick (`true`), or `false` after `stop`. |
| `Ticker.stop` | `() -> None` | Stop the daemon (idempotent). The tick channel is bounded at 1 and a slow reader **drops** ticks, as Go's `time.Ticker` does. Use `defer t.stop()`; without it the daemon lives until `main` ends. |

**Callback bodies.** `Semaphore.with` takes `fn() -> R`; pass a named function, an expression
closure, or a block-bodied closure (`fn() -> R:` plus its indented statements), or call `acquire` /
`defer release` yourself. `Once` takes a named `fn`.

**Not provided:** `cancel.current()` (a task reading its own token) is an open item; a bare `Lock` /
`RwLock` is not added because `Shared`/`RwShared` guard one value and a multi-value lock has no real
consumer yet. See [`docs/design/stdlib-gaps.md`](../../design/stdlib-gaps.md) §2.

### `std.concurrency.pmap` — scoped parallel map
`import pmap from std.concurrency.pmap` (or `import std.concurrency.pmap`). Pure Chezzi over a
`parallel:` nursery + `Channel[T]`.

| function | signature | semantics |
| --- | --- | --- |
| `pmap` | `pmap[T, U](xs: List[T], f: fn(T) -> U) -> List[U]` | spawn one task per element, run `f` on each in parallel, return the results in **submission order** (`[f(xs[0]), f(xs[1]), …]`). |
| `pmap_limited` | `pmap_limited[T, U](xs: List[T], f: fn(T) -> U, limit: int) -> List[U]` | same, but at most `limit` tasks run `f` at once (a channel-as-semaphore token bucket). `limit > 0` required: `limit <= 0` faults with a message naming `limit`, before the nursery is entered. |

The result order is deterministic: the helper reassembles results by submission index (a `sort_by_key`
on the tagged results), **never** by completion order. The nursery lives inside the helper and joins
before the collect, so a task never outlives the call (structured concurrency); each task gets `f` by
handle. `pmap_limited` is also the standard concurrency limiter: use it to cap
parallel calls into a rate-limited resource.

### `std.concurrency.executor` — `Executor` and `Task`
`import Executor from std.concurrency.executor` (or `import Executor, Task, TaskCancelled from
std.concurrency.executor`). The pool is plain Chezzi over daemons and channels: `submit` queues a job
and returns its `Task[T]`. Every copy of a Task's handle shares one outcome (a `Shared` cache plus the
job's cap-1 channel), so a task holding a copy reads the same answer (CPython `Future`).

| item | signature | semantics |
| --- | --- | --- |
| `Executor.new` | `new(self, n: int) -> Executor` | Start `n` worker daemons; `n` is required and `n < 1` faults `Executor.new(n) needs n >= 1`. |
| `Executor.submit` | `submit[T](self, f: fn(cancel.Token) -> T) -> Task[T]` | Queue `f` and return its handle at once; never blocks. A shut-down pool returns an already-settled Task. |
| `Executor.shutdown` | `shutdown(self)` | Stop accepting work, close the queue, and wait for the workers. Raises no job fault. |
| `Executor.cancel` | `cancel(self)` | Drop every queued job (their `get()` is `!TaskCancelled`), trip every running job's token, and stop accepting; returns without waiting. Call `shutdown()` after it to join. |
| `Task.get` | `get(self) -> T!` | Block until the outcome is available, then return it: `?value`, or `!e` when the job faulted or was cancelled (CPython `Future.result()`, a `T!E` in place of a raise). A job fault appears only here. Idempotent and the same answer in every task. Does **not** flatten: a job returning `U!` gives `U!!`. |
| `Task.done` | `done(self) -> bool` | `true` once the job has finished, faulted, been cancelled, or been refused, in every task holding a copy of the handle. Never blocks, and never reads `false` after `true`. |
| `Task.cancel` | `cancel(self) -> None` | Drop a queued job; trip a running job's token (the job decides when to return); an ended job keeps its outcome. |

- **Go's exit rule.** A pool the program never shuts down is a set of daemon workers: nothing waits
  for it, so `main`'s end kills it and queued jobs never run. The idiom is `defer ex.shutdown()`.
- Every `get()` returns the same value (the outcome is cached on the handle), so
  `a := t.get(); a.push(3)` shows in the next `t.get()`, in any task (CPython
  `fut.result() is fut.result()`).
- A queued job cancelled by `t.cancel()` or `ex.cancel()` gets `!TaskCancelled()`, whose `error()` is
  `task cancelled` (CPython `CancelledError`).
- A job takes its Task's `cancel.Token`; write `fn(_): …` to ignore it.

Canonical shape: submit every job, `defer ex.shutdown()` (or `shutdown()`), then `.get()` each in a
fixed order. A Task's value is deterministic (it is `f()`); only *when* it runs varies, so await in a
fixed (e.g. submission) order. There is no `join_next()`/select-on-completion API.

### `std.concurrency.broadcast` — pub/sub over `Channel`

**`Broadcast[T]`**, **`Receiver[T]`**, **`Lagged`** and **`BroadcastError`**: the tokio `broadcast`
contract in pure Chezzi. `import Broadcast, BroadcastError, Receiver, Lagged from std.concurrency.broadcast`. Construct with
**`Broadcast[T].new(cap)`**. `b.subscribe()` gives a `Receiver[T]`, `b.send(v)` does not wait for receivers, and
`b.close()` ends every receiver's `for`. `rx.recv() -> T!BroadcastError`, `rx.try_recv() -> (T!Lagged)?`,
and `for r in rx:` gives `T!Lagged`. A receiver that fell more than `cap` values behind gets
`!Lagged(missed)` once (`!BroadcastError.Lagged(l)` from `recv`), then the oldest value still held.
Once the broadcast is closed and drained, `recv` gives `!BroadcastError.Closed` on every call, with
no fault, and `try_recv` gives `None`. The full contract is in
[`02-channel.md` §5c](../concurrency/02-channel.md).

### `std.cmp` — ordering generics (`Comparable`)
`max[T: Comparable](a, b) -> T` · `min[T: Comparable](a, b) -> T` ·
`clamp[T: Comparable](x, lo, hi) -> T`.

- `Comparable` embeds `Eq`, and `Eq` is free for every struct/enum (structural `==`), so defining
  `compare(self, other: Self) -> int` is enough. An `eq` is optional and only needed to *override* `==`.
  int/float/bool/str satisfy `Comparable` intrinsically, with no method to write.
- `Eq.ne(other) -> bool` is a bodied default (`not self.eq(other)`): every type that lists `Eq`
  inherits it, a written `ne` of the same signature wins, and `!=` still negates `eq` (it never
  calls `ne`). A direct call needs `import Eq from std.cmp`; a `[T: Eq]` bound names it already.
- Its `compare` is **total on floats**: a `NaN` operand returns an ordering int, never a fault. It uses
  the total order of `List.sort()`/`sort_by_key`/`min`/`max` (`f64::total_cmp`, `NaN` to one end;
  `+0.0` and `-0.0` are Equal, so sort is stable across them and `min`/`max` keep the first). The
  intrinsic `compare` is an ordinary method: `(1.5).compare(2.0)` is `-1`, the same answer a
  `[T: Comparable]` bound gives (see [A type's method set](../syntax/07-structs.md)).
- The `<`/`<=`/`>`/`>=` *operators* stay IEEE (`false` for every `NaN` comparison): that is the one
  divergence.
- `min` and `max` are written with `<`, so they obey the **operator** rule, not the total order: on a
  non-`<` tie both return the **first** argument (Python's rule), so a `NaN` operand propagates from the
  left (`min(nan, 1.0)` and `max(nan, 1.0)` are both `nan`; `min(1.0, nan)` and `max(1.0, nan)` are both
  `1.0`). Filter `NaN` first if that matters.
- `clamp` **faults** (`cmp.clamp: inverted bounds (lo > hi)`) when `lo > hi`, as Rust `clamp` panics;
  `lo == hi` is not inverted and clamps to that single point.

### `std.bisect` — binary search & sorted-insert (Python `bisect`)
Over an ascending-sorted `List[T: Comparable]` (compares with `<`, which dispatches through
`Comparable`). `bisect_left(xs, x) -> int` returns the leftmost insertion index (before equal elements);
`bisect_right(xs, x) -> int` (also `bisect(xs, x)`) the rightmost (after equal elements).
`insort_left(xs, x)` / `insort_right(xs, x)` insert `x` in place and keep `xs` sorted (O(n)
grow-then-shift, the cost of Python's `insort`).
**Limits:** no `key: fn(T) -> K` variant and no bare `insort` alias. `xs` MUST already be sorted
ascending; otherwise the results are undefined.

### `std.memoize` — result caching (`functools.cache`)
`memoize1(f: fn(K) -> V) -> fn(K) -> V` wraps `f` so each distinct argument is computed once and the
result cached (`K: Hashable`; `Hashable` embeds `Eq`, so it is a map key).

- The cache is an `RwShared[Map[K, V]]`, so the wrapper works from any task: a call in a spawned task or
  a pool job reads and fills the same cache as its creator, as CPython `functools.cache` does from
  any thread. Lookups and inserts are O(1) expected.
- The cache holds each result by handle (M3.3), so every call with an equal argument, in every task,
  returns the **same object** (CPython `f(1) is f(1)`; a mutation of the result is visible to every
  caller).
- Two tasks that miss one key at the same moment may both run `f`, as with CPython's `functools.cache`;
  the first insert wins and both get it.

**Limit:** single-argument only. A tuple of Hashable args is a valid map key, so you can write an N-arg
wrapper that keys a `Map[(A, B), V]`; or curry, or pack the args into a struct with `hash` and `eq` and memoize
the single-arg wrapper.

### `std.duration` — Go-like first-class time spans
Pure Chezzi (no native seam). `import std.duration`. `Duration` (access as `duration.Duration`) is a
plain struct over a single int of **milliseconds**.
- **Constructors** (free fns): `millis(n)`, `seconds(n)`, `minutes(n)`, `hours(n)` → `Duration`.
- **Accessors** (methods): `d.as_millis() -> int`, `d.as_seconds()/as_minutes()/as_hours() -> float`.
- **Arithmetic** (methods): `d.add(o)`, `d.sub(o)`, `d.scale(k: int)` → `Duration`.
- **`d.to_string() -> str`**: Go `time.Duration.String()` decimal-seconds shape: `"0s"`, `"250ms"`,
  `"1.5s"`, `"1m30s"`, `"1h0m0s"`, negatives prefixed `"-"` (`"-1.5s"`).
- **`parse(s: str) -> Duration!`**: inverse of `to_string`; also accepts Go's looser forms: optional
  leading `+`/`-`, one or more `<number><unit>` groups (units `h`/`m`/`s`/`ms`, unordered and summed),
  decimal magnitudes (`"1.5h"`, `".5s"`, `"0.25s"`), and a bare `"0"`. Malformed input (empty, no unit,
  unknown unit, multiple dots, trailing dot, oversized magnitude) is a **clean `!e`**, never a fault. A
  magnitude is accepted iff the WHOLE duration fits `i64` milliseconds, checked per unit, so
  `"2562047788015ms"` (2.5e12 ms) and `"100000000000h"` (3.6e17 ms) are both `?v`, while
  `"2562047788016h"` (9223372036857600000 ms, above `i64::MAX`) is `!"duration out of range"`.
  Round-trips exactly (`parse(d.to_string())` ⇒ `d`) for every magnitude the parser accepts, both `int`
  extremes included: `parse(millis(i64::MAX).to_string())` and `parse(millis(i64::MIN).to_string())`
  both round-trip. The negative side reaches one further, as in Go: `parse("-9223372036854775808ms")`
  is `?v` (`i64::MIN`) while `"9223372036854775808ms"` is `!e`.
- **`since(start: float) -> Duration`**: elapsed time since a `time.monotonic()` reading (imports native
  `std.time`; floors to whole ms). **`sleep(d: Duration)`**: delegates to native `sleep_ms`.

**Why milliseconds:** ms matches `sleep_ms`/`timer(ms)` and overflows an i64 only at ~292 **million**
years (a Go nanos i64 caps at ~292 years). Microseconds/nanoseconds are **unrepresentable**:
`parse("1us")`/`parse("1ns")`/`parse("1µs")` are a clean `!e`, and a fractional literal below 1ms
(e.g. `"0.0005s"`) floors to `0ms`.
