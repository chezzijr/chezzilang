## 7. CLI, JSON and concurrency utilities

Pure-Chezzi helper modules over the builtin types
and the concurrency primitives.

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
`insert`/`remove`/`get_or_insert` are single-entry writers under the box's **one update guard**. Lookups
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

### `std.concurrency.sync` — `Once`, `Semaphore`, `Event`, `Ticker`, `memoize1`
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

**`memoize1(f: fn(K) -> V) -> fn(K) -> V`** (formerly `std.memoize`) wraps `f` so each distinct
argument is computed once and the result cached (`K: Hashable`). The cache is an
`RwShared[Map[K, V]]`, so the wrapper works from any task and returns the same object per equal key;
two simultaneous misses may both run `f`. Single-argument only.

**Not provided:** `cancel.current()` (a task reading its own token) is an open item; a bare `Lock` /
`RwLock` is not added because `Shared`/`RwShared` guard one value and a multi-value lock has no real
consumer yet. See [`docs/design/stdlib-gaps.md`](../../design/stdlib-gaps.md) §2.

### `std.concurrency` — scoped parallel map helpers
`import pmap, pmap_limited from std.concurrency` (or `import std.concurrency` and call
`concurrency.pmap(...)`). Pure Chezzi over a `parallel:` nursery + `Channel[T]`; the helpers are
module functions on `std.concurrency`, with no submodule.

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
  `[T: Comparable]` bound gives (see [A type's method set](../syntax/05-structs.md)).
- The `<`/`<=`/`>`/`>=` *operators* stay IEEE (`false` for every `NaN` comparison): that is the one
  divergence.
- `min` and `max` are written with `<`, so they obey the **operator** rule, not the total order: on a
  non-`<` tie both return the **first** argument (Python's rule), so a `NaN` operand propagates from the
  left (`min(nan, 1.0)` and `max(nan, 1.0)` are both `nan`; `min(1.0, nan)` and `max(1.0, nan)` are both
  `1.0`). Filter `NaN` first if that matters.
- `clamp` **faults** (`cmp.clamp: inverted bounds (lo > hi)`) when `lo > hi`, as Rust `clamp` panics;
  `lo == hi` is not inverted and clamps to that single point.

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

### `std.flag` — Go-style CLI arg parsing
Pure-Chezzi CLI parser over `os.args()` (which already omits argv[0], so `fs.parse(os.args())` is the
direct Go `flag.Parse(os.Args[1:])` analog). `import std.flag`.

`new() -> FlagSet` builds an empty set; register flags on it, then `parse` a `List[str]`:
```chezzi
fs := flag.new()
fs.str_flag("name", "world", "who to greet")   # (name, default, help)
fs.int_flag("count", 1, "how many times")
fs.bool_flag("verbose", false, "chatty output")
match fs.parse(os.args()):
    ?rest: ...                               # rest = the leftover positionals
    !e:   print(e.error())
```

| Member | Behaviour |
|---|---|
| `str_flag(name, default, help)` · `bool_flag(name, default, help)` · `int_flag(name, default, help)` | Register a flag (each mutates the set). |
| `parse(args: List[str]) -> List[str]!` | `?positionals` on success (Go's `Parse()` + `Args()` in one); a clean `!e` on an unknown flag / missing value / non-int (**never faults** on bad user input). |
| `get_str(name) -> str` · `get_bool(name) -> bool` · `get_int(name) -> int` | The registered default until `parse` overwrites it. **Panics** on an *unregistered* name (a programmer error), closer to Python argparse's `AttributeError` than to Go, whose `flag.Lookup` returns `None`. |
| `positionals() -> List[str]` | The positionals of the last `parse`. |
| `usage() -> str` | Go `PrintDefaults` style, one line per flag in registration order. It prints each flag's **registered** default (Go's `Flag.DefValue`), never the parsed value: Go 1.26.6 still prints `how many (default 1)` after `Parse(["--count","3"])`. |

`std.flag` keeps parsing flags **after** the first positional, unlike Go:
`fs.parse(["a", "--name", "x", "b"])` gives `?(["a", "b"])` with `name = "x"`. Go 1.26.6
`flag.FlagSet.Parse` stops at the first non-flag (`name` unchanged, `Args() = [a --name x b]`).
CPython 3.14.7 `argparse.parse_known_args(["a","--name","x","b"])` gives
`(Namespace(name='x'), ['a', 'b'])`, which is what this parser does. Go's rule would silently stop
parsing flags that working programs pass.

Recognized syntax (Go conventions):
- `--name value` / `--name=value` / `--verbose` (bool presence) / `--verbose=false` (the `=`-value
  accepts Go's `strconv.ParseBool` set: `1 t T TRUE true True` / `0 f F FALSE false False`).
- `--` terminator: every later token is a positional.
- `--help` and `-h` return `!("flag: help requested\n" + usage())` (the `ContinueOnError` analog of Go's
  `ErrHelp`; never prints or exits). A user-registered `help`/`h` flag wins over this, as in Go.
- One or two leading dashes are stripped, so a flag named `n` answers to **both** `-n` and `--n` (strict
  Go registers each spelling separately); a lone `-` is a positional. A third dash, `-=x` or `--=x` is
  Go's `!"bad flag syntax: <tok>"`.
- An **int** flag parses Go's `strconv.ParseInt(s, 0, 64)` syntax (what Go's `flag.Int` runs): a
  `0x`/`0o`/`0b` prefix (any case) picks the base, a leading `0` is **octal** (`-n 010` → 8), `_` is
  allowed between digits (`0_10` → 8, `0x_1f` → 31, `1_000` → 1000), and `" 3"`, `"3 "`, `08`, `1__0`,
  `0x`, `+-5` are an `!e` (`flag --n: cannot parse '08' as an integer`); a value outside the i64 range
  is an `!e` naming the range.
- `parse` **replaces** the positionals on every call (Go `FlagSet.Parse`), but never resets flag
  **values**: those persist across calls, as in Go.

Not provided: required-flag enforcement, subcommands, duplicate-registration detection.

### `std.log` — leveled logging
Pure-Chezzi leveled logger over `std.io` (Go `log`/`slog` + Python `logging`). `import std.log`.

Levels (Go `slog` order and names: `WARN`, not Python's `WARNING`): `DEBUG(0) < INFO(1) < WARN(2) <
ERROR(3)`, exposed as module fns (`log.DEBUG()` … `log.ERROR()`) so callers pass them explicitly.

```chezzi
lg := log.new()              # min level INFO, output to stderr (both are the Python/Go defaults)
lg.debug("noisy")            # DROPPED — below INFO
lg.info("served")            # → stderr: "INFO served"
lg.warn("careful")           # → stderr: "WARN careful"
lg.set_level(log.DEBUG())    # now debug() passes
```
`new(min_level: int = 1, to_stderr: bool = true) -> Logger` (default min = `INFO`, output to
**stderr**, the default of both Python `logging` and Go `log`/`slog`; pass `to_stderr=false` to route
to stdout). Methods (mutable self): `debug/info/warn/error(msg)` format `"LEVEL message"` and write to
the target, gated by the min level (a message below it is dropped); `set_level(level)` ·
`set_prefix(p)`.

**Timestamps are opt-in and injectable.** A live clock makes output non-deterministic, so the core is a
pure `format_line(level, msg) -> str` ("LEVEL message"). For a real timestamp, call `set_prefix(stamp)`
with a value you own (e.g. from `std.time` / `std.datetime`); it is prepended (with a space) to every
line, and `set_prefix("")` clears it. `std.log` imports no clock.

Not provided: handlers/formatters, hierarchical (named) loggers, structured key/value fields.

### `std.iter` — list/iterator helpers
`enumerate(xs) -> List[(int, T)]` · `zip(xs, ys) -> List[(A, B)]` · `map(xs, f)` · `filter(xs, pred)` ·
`fold(xs, init, f)` · `reduce(xs, f) -> T` · `sum(xs: List[int]) -> int` · `take(xs, n)` ·
`drop(xs, n)` · `any(xs, pred) -> bool` · `all(xs, pred) -> bool` · `find(xs, pred) -> T?` ·
`flatten(xss) -> List[T]`.

Eager helpers return a new `List` unless noted, input order preserved:
- `flat_map(xs, f) -> List[U]`: apply `f` to each element and concatenate the returned lists one level
  deep (`flatten(map(...))` in one pass).
- `sorted(xs) -> List[T]`: a new ascending list, stable; input untouched. `T` is `Comparable`, so
  builtins, tuples/lists of them, and `Comparable` structs/enums work; `T?` does not. The order is
  exactly `List.sort`'s.
- `partition(xs, pred) -> (List[T], List[T])`: `(matching, rest)`, each in input order. The matching
  list is first, unlike more-itertools' lazy `partition` (non-matching first).
- `group_by(xs, key) -> List[(K, List[T])]`: the **whole** list grouped in **first-seen key order**;
  a key that returns later joins its first group. `K` must be `Hashable`.
- `chunk_by(xs, key) -> List[(K, List[T])]`: **consecutive** runs with an equal key only; `K` needs
  `Eq`. `chunk_by([1,1,2,1], fn(x): x)` → `[(1,[1,1]),(2,[2]),(1,[1])]`.
- `zip_longest(xs, ys) -> List[(A?, B?)]`: zip to the longer length, padding the short side with
  `None`. If `A` is itself optional the wrappers nest, so a real `None` element is `?None` and a pad
  is plain `None`; use `zip` for non-optional elements.
- `combinations(xs, r)` / `permutations(xs, r) -> List[List[T]]`: `r == 0` → `[[]]`, `r < 0` or
  `r > len` → `[]`; otherwise CPython `itertools` order. Each chosen element costs one VM frame, so
  an `r` near the engine's 10 000 call-depth cap faults.
- `product(xs, ys) -> List[(A, B)]`: the first list is the outer loop; two arguments only.
- `tee(xs) -> (Iterator[T], Iterator[T])`: two independent cursors over a **List** (not a `List`
  result). Chezzi generators are not clonable, so materialize another iterator first
  (`List.from_iter(it)`).

- `reduce` needs a **non-empty** list: with no seed there is no accumulator, so an empty list faults
  `reduce: empty list with no initial value` (recoverable, catchable by `recover:`). Use
  `fold(xs, init, f)` if the list can be empty.
- `sum` is **int-only** (empty → `0`): the free-function form of `xs.sum()`. For a float list use the method, which is generic.

**Lazy adapters (itertools)** return a lazy `Iterator[T]` (a generator, not a `List`) and pull from
their source only as the consumer pulls, so an infinite source under `islice` terminates:
- `count(start=0, step=1) -> Iterator[int]`: infinite arithmetic counter.
- `repeat(x, n=-1) -> Iterator[T]`: `x` forever if `n<0`, else `n` times.
- `cycle(xs) -> Iterator[T]`: endlessly repeat a list's elements; an **empty list is immediately done**.
- `chain(a, b) -> Iterator[T]`: all of `a` then all of `b` (**two args only**).
- `islice(it, stop) -> Iterator[T]`: the first `stop` elements of any iterator; `stop<=0` = empty.
- `imap(it, f) -> Iterator[U]` / `ifilter(it, pred) -> Iterator[T]`: the **lazy** siblings of the eager
  `map`/`filter` (Chezzi overloads no function by argument type; only a type's method a parameterized protocol keys,
  such as `from`, may repeat).
- `scan(xs, init, f) -> Iterator[A]`: yield `init`, then the running fold after each element; there are
  `len(xs) + 1` values (Python `accumulate(..., initial=init)`).
- `pairwise(xs) -> Iterator[(T, T)]`: consecutive pairs; fewer than two elements yields nothing.
- `take_while(it, pred)` / `drop_while(it, pred) -> Iterator[T]`: pull while `pred` holds / skip that
  prefix then yield the rest. Both accept any iterable through `[S: Iterable[T], T]`.

`islice`/`imap`/`ifilter` accept **any iterable** (a list, set, str, user `next()` struct, a `.iter()`
cursor, or another generator) through the `[S: Iterable[T], T]` bound.

Random helpers call `std.rand` (seed with `rand.seed(n)` for reproducibility); they are pure Chezzi
because the native seam cannot return a generic `List[T]`. The PRNG is **predictable from its
output**, so never use them to shuffle or pick something an adversary must not guess (see `std.rand`):
`shuffle(xs) -> List[T]` (new randomly-permuted list, Fisher–Yates, non-mutating) ·
`choice(xs) -> T?` (`None` on empty) ·
`sample(xs, k) -> List[T]` (`k` elements without replacement; `k` clamped to `[0, len]`).

### `std.json` — JSON
```chezzi
enum Json:
    Null
    Bool(bool)
    Int(int)
    Num(float)
    Str(str)
    Arr(List[Json])
    Obj(Map[str, Json])
```
`parse(s) -> Json!` · `stringify(j) -> str` · `encode(x) -> str` · `is_null(j) -> bool` ·
`as_bool(j) -> bool?` · `as_float(j) -> float?` · `as_int(j) -> int?` ·
`as_str(j) -> str?` · `as_object(j) -> Map[str, Json]?` · `as_array(j) -> List[Json]?` ·
`get(j, key) -> Json?` · `at(j, i) -> Json?` · `len(j) -> int` (faults on
`Null`/`Bool`/`Num`/`Int`: a scalar has no length, like CPython's `len(None)` `TypeError`).

> **Nesting depth is capped at `MAX_NEST_DEPTH = 2000` on both `parse` and `stringify`.** Both count the
> same way (the outermost array/object is level 1 and a scalar adds no level), so every document
> `stringify` (and `encode`) returns parses back. Past the cap, `parse` returns `!"exceeded max depth"`
> (as Go's `encoding/json`; CPython raises a catchable `RecursionError`). `stringify` has no `T!E`, so a
> document built in memory past the cap **faults** with `json.stringify: exceeded max depth`
> (recoverable under `recover:`), as CPython's `json.dumps` raises `RecursionError`.
>
> The cap is stricter than CPython's (accepts 50 000) and Go's (10 000). `std.json` runs on the VM:
> each nesting level costs **2 VM frames** against the engine's 10 000-frame call-depth cap, so the
> absolute ceiling is ~5 000. `2000` leaves headroom for the caller's frames. Deeper documents are
> rejected **cleanly**. An iterative parser would lift the limit.

> **`encode(x) -> str` is the `dumps`-shaped inverse of `decode[T]`:** `decode[T](encode(x))` gives back
> `x`. It accepts bool, int, float, str, `List`, tuple, `Map` with `str` keys, a struct (in declaration
> field order), `?v`/`None`, and an already-built `Json` value (passed through unchanged). (There is no
> bare `None` *value*: `None` is a type spelling only, and `json.encode(None)` is `unknown name 'None'`;
> the JSON null you get back out is `Json.Null`, produced by `None`.) It **faults** (recoverably) on a
> `T!E` (``json.encode: cannot encode a result value (`T!E`)``), on any other enum
> (`json.encode: cannot encode enum <name>`), and on any other object (`json.encode: cannot encode <type>`).
> It has its own nesting-depth cap of 2 000, separate from `stringify`'s, because a struct is a
> reference value and may be cyclic. The cap counts BRACKETS, as `parse`/`stringify` do: the outermost
> `List`/`Map`/`Struct` is level 1; a scalar, `None`, an already-built `Json` value and a `?v` wrapper
> add no level, so a `T?`-linked chain reaches the depth a plain nested object does; an empty container
> still occupies its own level.

**Integers.** An integer-shaped JSON numeral inside the i64 window decodes to `Json.Int` and round-trips
byte-exact: `as_int` and `json.decode[int]` read it directly, never through f64, so a 19-digit id
survives intact. A numeral outside that window (or a fractional/exponent numeral) falls back to
`Json.Num` (an f64), because Chezzi has no bignum. **`as_int` and `json.decode[int]` stay total at that
fallback's float→int boundary**: they never saturate to a wrong value or fault. A number clearly
outside the `int` (i64) range (e.g. `1e30`, `18446744073709551615`) or non-finite yields `None` from
`as_int` and an `!e` from `json.decode[int]`; `i64::MAX` / `i64::MIN` still round-trip. **f64 caveat
(the `Json.Num` fallback only):** a fallback integer is an f64 (53-bit mantissa), so an input that
rounds to exactly `±2^63` (this includes `i64::MAX`/`i64::MIN` themselves and neighbours like
`9223372036854775808`) decodes to `i64::MAX`/`i64::MIN` instead of `!e`/`None`. `as_int` truncates a
fractional number (`as_int(2.5)` → `?2`).

**Non-finite floats:** standard JSON has no `NaN`/`Infinity`, so `stringify` **faults** (recoverable)
with `cannot serialize non-finite float to JSON` when a `Json.Num` holds `NaN`, `+inf` or `-inf` (Go's
`encoding/json` policy, not Python's non-standard tokens). `parse` **rejects** any numeral whose
magnitude overflows f64 (`1e400` → +inf, `-1e400` → -inf) with an `invalid number: value out of range`
error (located), so `parse`→`stringify` round-trips for every value `parse` accepts. Finite floats of
any magnitude (e.g. `1e300`) parse and stringify normally; underflow to `0.0` (`1e-400`) is accepted.

**Control chars & number grammar (RFC-8259):** `stringify` `\u00XX`-escapes control characters
`U+0000..U+001F` that lack a shorthand escape (Go's policy), so its output is always valid JSON.
`parse` **rejects** a raw control char inside a string literal (`invalid control character in string`,
located) and a leading-zero integer (`01`, `007`, `-01`) with `invalid number: leading zero` (located):
a `0` must be a lone `0`/`-0` or followed by `.`/`e`, as in Python's `json.loads`. (`0.5`, `0e1`, `10`
are valid.)

**Located parse errors:** every `parse` `!e` names a position: `<message> at line L column C (char N)`,
CPython's exact shape. A single-character error names that character; a multi-character token error
names where the TOKEN BEGAN: an unterminated string names its opening quote, a bad `true`/`false`/`null`
names the word's first letter, a malformed fraction names its `.`, a malformed exponent names its
`e`/`E`. `json.parse` on the two-line document `{"a": 1,\n "b": }` returns
`!"unexpected character '}' at line 2 column 7 (char 15)"`, the position CPython's `json.loads` gives.
The two `exceeded max depth` returns carry no location (CPython's `RecursionError` carries none). Three
cases differ from CPython 3.14: its trailing-comma diagnostics point at the comma where Chezzi points at
the bracket; an invalid string escape names the escape character where CPython names the backslash;
and `invalid number: leading zero` names the numeral's start where CPython names its second digit.

**`json.decode[T](s) -> T!`** (a `std.json` member called with one type argument, not a global builtin)
deserializes into a struct / `Map[str, V]` / `List[T]` / tuple / scalar:
- A missing key whose struct field has a default takes that default, evaluated afresh as `S(...)`
  evaluates it (a default that faults is a fault, not an `!e`).
- A missing key with no default is `!e` (`decode: missing key 'f' at $`).
- A `T?` field with no default accepts null-or-absent. `null` for any non-`T?` field is `!e`, also when
  it has a default (serde's rule; Go's `json.Unmarshal` would keep the default).
- Extra keys are ignored. Recursive/generic struct targets are rejected (use the `Json` enum).
- A **tuple** target takes a JSON array of exactly the tuple's arity (what `encode` emits), so
  `decode[(int, str)](encode((1, "x")))` round-trips (also as a struct field or a `List` element). A
  shorter or longer array is an `!e` (`decode: expected an array of 2 elements at $, found 1`).

`decode[T]` means JSON only on the `std.json` module itself (`import std.json`, or an alias such as
`import std.json as j`). Elsewhere `x.decode[T](s)` is an ordinary method call: a user type's own
`decode[T]` method runs, a local that shadows `json` is that local, and a receiver with no `decode`
method is a type error.

`json.decode[T]` is also a value of type `fn(str) -> T!` (Rust's `str::parse::<i32>` as a value):
`d := json.decode[int]` then `d("5")` is `?5`, and `["1", "2"].map(json.decode[int])` is `[?1, ?2]`.
A typed position pins `T` (`d: fn(str) -> int! = json.decode`). An unpinned `d := json.decode` is
rejected with the instantiate hint (`json.decode[<T>]`), also `[].map(json.decode)`, because each value
is compiled for its `T`. `import decode from std.json` is an error: decode has no runtime member.

A JSON *literal in Chezzi source* clashes with string interpolation, so use a raw string
(`r"""{"k": 1}"""`, verbatim, preferred) or double the braces (`"{{ }}"`); a bare `{…}` in a normal
string is interpolation.

### `std.cancel` — cooperative cancellation & timeouts
`struct Token` with methods `cancelled() -> bool` · `reason() -> str?` · `cancel() -> None` ·
`done() -> Channel[bool]` (use in `wait:`) · `deadline_at() -> float` · `derive() -> Token` (linked child).
Constructors: `manual() -> Token` · `timeout(ms: int) -> Token` · `derive(parent: Token) -> Token`.

- Registration follows Go's `context.WithCancel`: `derive()` is **O(1)**: it registers the child in its
  IMMEDIATE parent only (no ancestor walk). `cancel()` cascades **downward**, draining each node's child
  registry and marking every transitive descendant it reaches.
- A child also keeps a `parent` link that `cancelled()`/`reason()` fall back to, so an interrupted
  cascade cannot lose a subtree. Those two are therefore at best **O(depth)**, and measured end to end
  they are **QUADRATIC** in depth: 0.53 µs at depth 0, 19 µs at 25, 56 µs at 50, 178 µs at 100, 622 µs
  at 200, 2360 µs at 400 (release binary; 1 000 polls per depth). The GC mark pass re-walks the deep
  chain, so the per-ancestor cost grows with depth (see [`benchmarks.md`](../../contributing/benchmarks.md)).
  A deep `derive()` chain polled in a CPU loop degrades quadratically; Go's context error check is a
  flat O(1) at every depth.
- Cancellation is **cooperative** (see `concurrency.md`): a task blocked in a
  `std.io`/`std.fs`/`std.process`/`std.request` call sees the token only once that call returns; those
  are [uninterruptible while in flight](04-native.md#blocking-calls-cannot-be-interrupted).

---

> Source: native modules are Rust under `src/native/*.rs`; the pure-Chezzi modules are `.chz` files
> under `std/`. The checker and the VM dispatch built-in type methods and global builtins.
