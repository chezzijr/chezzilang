## 3. Runtime types (concurrency & iteration)

These types come from the language/runtime; see [`concurrency.md`](../concurrency/01-model.md) for the full model.

> **`Shared` / `RwShared` / `Atomic` / `AtomicInt` are members of `std.concurrency`** (`Executor` and
> `Task` live in `std.concurrency.executor`). A
> program names them like any module member: `import Shared from std.concurrency` (or `import Shared as
> Box from std.concurrency`) binds the bare name, and `import std.concurrency` gives
> `concurrency.Shared(0)` / `concurrency.Shared[int]`. A whole-module import binds no bare name. Without
> an import, `Shared(0)` is `unknown type 'Shared'; import it from std.concurrency (`import Shared from
> std.concurrency`)`. `Channel` is global (no import). `timer(ms)` is an ordinary `std.time` function
> (`time.timer(ms)` or `import timer from std.time`). `net.Socket` / `net.Listener` and `std.ffi`'s
> `ptr`, `owned_str` and widths follow the same rule; they are type-only (`net.Socket(...)` is rejected:
> a value comes from a module function). A module that declares its own `struct Shared` has its own
> type of that name.

### `Channel[T]` — FIFO mailbox
Three shapes:

| Constructor | Shape | `send` |
|---|---|---|
| `Channel[T]()` | **unbounded** FIFO | never blocks |
| `Channel[T](0)` | **rendezvous** (Go's `make(chan T)`) | blocks until a receiver is already waiting |
| `Channel[T](cap)`, `cap > 0` | **bounded** FIFO (Go's buffered channel) | blocks/parks while `cap` messages are queued; resumes once a `recv` frees a slot |

A full/rendezvous `send` that no task can ever take blocks, and once every task of the run is
blocked the run ends with `deadlock: every task is blocked`, not an over-fill.

Methods: `send(x: T) -> None` · `try_send(x: T) -> bool` (`false` = closed, full, **or** rendezvous
with no waiting receiver; never blocks) · `recv() -> T!RecvError` (`!RecvError` on every call once
closed and drained, no fault) · `try_recv() -> T?` (`?v` if queued or
offered by a parked sender, `None` otherwise) · `close() -> None` · `trip() -> None` (permanent
level-trigger latch, **`Channel[bool]` only**, gated by `where T: bool`, since it always delivers
`true`; the primitive behind `std.cancel`'s `done()`) · `len() -> int` (buffered values only; a parked
sender's value is not counted, as in Go) · `cap() -> int` (`-1` for unbounded, `0` for rendezvous, the
bound otherwise). Iterate received values with `for v in ch:` (ends when closed and drained).
Backpressure changes only *which* task runs *when*, never the value sequence a consumer sees.

**Divergence from Go: `Channel[T]()` is NOT `make(chan T)`.** Go's no-argument channel is rendezvous;
Chezzi's is UNBOUNDED, because the standard library and existing programs depend on the no-arg form
never blocking. Port Go's `make(chan T)` to `Channel[T](0)`.

### `Shared[T]` — cross-task shared cell
`get() -> T` · `set(x: T) -> None` · `update(f: fn(T) -> T) -> None` · `read(f: fn(T) -> R) -> R`.

**Where the value lives.** M3.3: a `Shared[T]` holds ONE value by handle, behind one guard (Go
`struct { mu sync.Mutex; v T }`). `update(f)` runs `f` in the caller's task **on the live value, in
place**, while the task holds the guard: `s.update(fn(t): hit(t))` with `hit` doing `t.hits += 1`
and returning `t` copies nothing, however large `t` is. The value `f` returns is the new value.
`Shared.read(f)` runs `f` the same way and returns its result; a mutation `f` makes **persists**.
**`get()` returns the live value; write it only inside `update`** (a write outside the guard races
another task's `update`, the user's bug as in Go). The same holds for `RwShared.get` and
`Atomic.load`.

**The closure rule.** A closure given to `update` / `read` is an ordinary call in the caller's task:

- Its captures are the caller's bindings: a write to one lands. A capture or a module global the
  closure stores into the state is that object itself; store `G.copy()` to keep the box's own value.
- It reads and writes the run's one copy of each module global (M3.1).
- A fault inside the closure is raised in the caller and `recover:` catches it; the box keeps
  serving, and the value is **what the closure left** (a `push` made before the fault stays).
- It may block (a channel wait, a sleep): the guard belongs to the task and stays with it. A slow
  closure blocks every other user of the box, as with Elixir's `Agent`: keep it short.

`update(f)` runs `f` **under the box's process-global guard**, so the read-modify-write is atomic
against other tasks (a `get`-then-`set` races). `set` and `get` take the same guard, so a cross-task
`set` racing an in-flight `update` **blocks** and lands instead of being overwritten.

**Reentrancy limit:** `f` must not take the **same** box's guard. The result at every worker count:

| from inside `s.update(f)` / `rw.write(f)` / `rw.read(f)` | behaviour |
|---|---|
| `s.get()` / `s.read(g)` / `s.set(x)` / `s.update(g)` — same `Shared` box | **blocks for good** on its own guard (Go: `Lock` in `Lock` deadlocks) |
| `rw.get()` / `rw.read(g)` / `rw.set(x)` / `rw.write(g)` — same `RwShared`, inside its `write` | **blocks** the same way |
| `rw.set(x)` / `rw.write(g)` — same `RwShared`, inside its `read` | **blocks** the same way (Go: `Lock` in `RLock` deadlocks) |
| `rw.get()` / `rw.read(g)` — same `RwShared`, inside its `read` | legal while no writer waits; past a waiting writer it **blocks** behind the writer (Go: a recursive `RLock` with a writer queued deadlocks) |
| `print(s)` | legal: a print takes no guard and shows the value as it is |

A cross-task `set`/`update`/`write` on the SAME box from a *different*, healthy task BLOCKS behind the
guard. A re-lock or a lock cycle (an AB-BA cycle across boxes) has no fault of its own: its tasks
block, and once every task of the run is blocked the one deadlock check ends the run with
`deadlock: every task is blocked`, each listed as `waiting for the Shared guard` (or `the RwShared
guard`) at its call. No `recover:` catches it. If another task still runs, the run hangs, as in Go.

### `RwShared[T]` — cross-task read-write cell (many readers OR one writer)
`get() -> T` · `set(x: T) -> None` · `read(f: fn(T) -> R) -> R` (shared read guard; returns `f`'s
result, no write-back) · `write(f: fn(T) -> T) -> None` (exclusive write guard; `Shared.update` under
the write lock). Use it over `Shared` when reads dominate. Same reentrancy limit as `Shared.update`
(see the table above). `write` and `read(f)` run `f` on the live value, under the write guard and
the read guard. Constructed value-first: `RwShared(v)`; an optional turbofish pins (and is checked
against) the element type: `RwShared[T](v)` (a mismatch like `RwShared[str](0)` is a type error).

**`RwShared[T]` has exactly these four methods, for every `T`.** It has no container methods:
`r.len()`, `r.at(i)`, `r.fold(...)` on an `RwShared[List/Map/Set]` is a checker "no method" error whose
help line names the collection to use (`use ConcurrentList from std.concurrency.collection`). Share a
container through [`std.concurrency.collection`](07-cli-concurrency.md#stdconcurrencycollection--thread-safe-collections-over-rwshared)
(`ConcurrentList`, `ConcurrentMap`, `ConcurrentSet`, `ConcurrentCounter`), which owns the per-entry
readers and the single-entry writers.

How the collections read: the container is the box's one live `List` / `Map` / `Set`.
- The single-entry readers (`len`, `at`, `slice`, `get`, `contains`) take the read guard and return
  elements by handle; a key's `hash` runs before the guard, its `eq` under it.
- The walks (`for_each`, `fold`, `for_each_entry`, `fold_entries`) take a shallow copy of the
  collection under the read guard and loop over the copy with no guard held. A walk visits exactly
  the entries present when it starts, each once, whatever the callback or another task removes or adds
  meanwhile, and the callback may call any method of the collection it walks.

### `Atomic[T]` — cross-task atomic (numeric `T` for add/sub)
`load() -> T` · `store(x: T) -> None` · `exchange(x: T) -> T` · `cas(expected: T, new: T) -> bool` ·
`add(x: T) -> T` · `sub(x: T) -> T` (return the **new** value).
`cas` compares **structurally**, never through a user `eq`. A payload type that *reaches* a user `eq`
(its own, or one on any element/entry/field/payload the structural compare recurses into) is a
check-time error (use `Shared[T]`, which has no `cas`). The VM also switches the `eq` hook off for the
compare, so the guarantee holds where the checker cannot see the witness (a protocol existential
payload). A type parameter as the payload must carry the sealed bound **`StructuralEq`**
(`protocol StructuralEq`, exported by `std.concurrency`, import-gated like `Atomic`):
`fn mk[T: StructuralEq](v: T) -> Atomic[T]`. No type implements it; the checker grants it to every
type that reaches no `eq` hook. See [`concurrency.md`](../concurrency/01-model.md).

### `AtomicInt` — monomorphic **lock-free** int atomic
`load() -> int` · `store(x: int) -> None` · `exchange(x: int) -> int` · `cas(expected: int, new: int) -> bool` ·
`add(x: int) -> int` · `sub(x: int) -> int` (return the **new** value; overflow **faults**, like `+`/`-`).
The int sibling of `Atomic[T]`: it has no `[T]`, so a lock-free `std::sync::atomic::AtomicI64` backs it
(Rust `AtomicI64` / Java `AtomicInteger` / Go `atomic.Int64`) instead of a `Mutex`. Use it over
`Atomic(0)` for a hot int counter/flag under contention (measured ~2.7× faster than the Mutex-backed
`Atomic` on an 8-way counter; see [`benchmarks.md`](../../contributing/benchmarks.md)). Same import
gate as `Atomic`. Constructed `AtomicInt(v)` (one int arg; `AtomicInt(3.5)` is a type error).

### `Executor` and `Task` — from `std.concurrency.executor`

The pool is plain Chezzi (`std/concurrency/executor.chz`), built on daemons and channels; import it
from its module, not from `std.concurrency`:

```chezzi
import Executor from std.concurrency.executor

fn work() -> int:
    return 7

fn main():
    ex := Executor.new(4)
    defer ex.shutdown()
    t := ex.submit(fn(_): work())
    match t.get():
        ?v: print(v)
        !e: print(e.error())
```

| Member | Behaviour |
|---|---|
| `Executor.new(n: int)` | Start `n` worker daemons; `n` is required, and `n < 1` faults `Executor.new(n) needs n >= 1`. |
| `submit[T](f: fn(cancel.Token) -> T) -> Task[T]` | Queue the job and return its Task at once; never blocks (unbounded queue). On a shut-down pool the returned Task is already settled with the refusal. |
| `shutdown()` | Stop accepting work, close the queue, and wait for all `n` workers. Raises no job fault. |
| `cancel()` | Drop every queued job, trip every running job's token, stop accepting work; returns without waiting. Call `shutdown()` after it to join the workers. |
| `Task[T]` | `get() -> T!` returns `?value`, or `!e` for the job's own fault or `!TaskCancelled`; `done() -> bool`; `cancel()`. `get()` is idempotent and does **not** flatten: a job returning `U!` gives `U!!`. |

- **Go's exit rule.** Nothing waits for a pool the program never shuts down: its workers are daemons,
  killed at `main`'s end, so queued jobs never run. The idiom is `defer ex.shutdown()`.
- **A `chezzi test` test's pool** is that test's daemon group: a pool not shut down is cancelled at
  the test's end, so it cannot reach the next test; with `defer ex.shutdown()` the test waits.
- **A job's fault never ends the run**: it is its Task's `!e`, and siblings still run. A job's
  `--max-heap` abort is a hard halt and reports as the daemon's fault under `chezzi test`.
- **Cancellation is cooperative**: a queued job is dropped (`!TaskCancelled`, `error()` =
  `task cancelled`); a running job's token is tripped and the job decides when to return.
- The deadlock check is run-wide: a one-worker pool whose job `get()`s another job of the same pool
  ends with `deadlock: every task is blocked`. A partial deadlock hangs, as in Go.
- Full rules: [`concurrency/05-blocking-tasks.md`](../concurrency/05-blocking-tasks.md).

### `Socket` / `Listener` — from `std.net` (see §5)
- `Socket`: `read(n: int, timeout_ms: int? = None) -> str!` · `write(s: str, timeout_ms: int? = None) -> int!` ·
  `read_bytes(n: int, timeout_ms: int? = None) -> bytes!` · `write_bytes(b: bytes, timeout_ms: int? = None) -> int!` ·
  `close() -> None`. `timeout_ms` (Python `settimeout`, Rust `set_read_timeout`): `None` (the
  default) waits, `0` polls once, `n > 0` waits at most n ms and then gives `!"timeout"`; a negative
  value polls once, as `0`. It goes by position or by name (`s.read(10, timeout_ms=?50)`).
  `read` is a **`str`-only seam**: it decodes, and it never decodes lossily (no U+FFFD, ever):
  - `n` bounds the NEW bytes taken off the socket. If the previous read ended mid-codepoint, its ≤3-byte
    tail is carried on the socket and prepended here, so `read(n)` can return **up to `n + 3` bytes**,
    and reading valid text in a loop (even `read(1)`) reassembles it **byte-exactly**.
  - **A read blocks until it has at least one whole character.** A chunk that ends mid-codepoint cannot
    go to a `str` seam, so the read waits for the rest of it (the contract of Go's
    `bufio.Reader.ReadRune` and Python's text-mode socket file). The two escapes are `timeout_ms` and
    the peer closing (which errors, see below, and does not drop the tail). `timeout_ms` bounds the
    **whole call** on every path (a plain read, one that parks, and one reached inside a callback like
    `list.map`): the deadline is fixed when the call starts, so finishing a split codepoint never
    re-arms it. A timed-out read keeps the carried tail for the next read; no bytes are lost.
  - **Timeout vs. incomplete UTF-8:** on **every** timeout path, `!"timeout"` means *nothing arrived*.
    If the call took 1–3 bytes off the wire that did not complete a character, you get
    `!"incomplete utf-8: …"` instead, because those bytes stay on the socket; read again to finish the
    character. (`read_bytes`/`write`/`accept` never decode, so their timeouts are always `"timeout"`.)
  - **`read(n, ?0)` polls once.** Same classification: `!"timeout"` if nothing arrived,
    `!"incomplete utf-8: …"` if the poll took a partial character. Both are "not ready yet" signals for a
    poll loop.
  - `read(0)` (or a negative / computed-zero `n`) is a **no-op** `?""`: it never touches the socket,
    never reports EOF, and leaves any carried tail for the next read. It still reports a closed socket
    (`!"read on a closed socket"`).
  - Two tasks may share one `Socket` (a task gets it by handle): each `read` takes its
    bytes off the socket and decodes them as ONE atomic step, so concurrent readers see wire order (they
    still must not both *block* on it: a second parked op on a shared socket is a fault).
  - Bytes that are not UTF-8 (a **binary payload**) → `!"invalid utf-8 on the socket: …"`.
    **Nothing is discarded, and the error is sticky:** valid text that arrived *before* the bad byte is
    delivered first (a normal `?v`), and the undecodable bytes stay on the socket, so every later
    `read` returns the same `!e`. Switch to `read_bytes` (below), which hands them over byte-exactly.
  - An incomplete codepoint left when the peer closes → `!"invalid utf-8 at eof: …"`.
  - `close()` returns `None` (no error channel): a still-carried tail at `close` is dropped. The EOF
    error surfaces on the `read` that sees the close, not on `close`.
  - `close()` from another task wakes a task parked in `accept`/`read`/`read_bytes`/`write`/`write_bytes`
    on the same handle; that call returns `!"<op> on a closed listener|socket"` (Go's `Close`
    cancelling a blocked `Accept`/`Read`).
  - `write`/`write_bytes` return `?len` only after every byte is sent (Go's `Conn.Write`). If the
    socket is closed, the `timeout_ms` deadline passes, or the OS reports an error first, the call
    returns `!e` and does not report the bytes already sent. `write(s, ?0)` returns `!"timeout"`
    unless the whole payload fits at once.
  - **Binary payloads: use `read_bytes` / `write_bytes`.** They never decode, so any payload survives
    byte-exactly. Differences from the `str` `read`: `read_bytes(n)` returns **at most `n`** bytes;
    `?(b"")` is the EOF sentinel; `read_bytes(0)` is a no-op `?(b"")` that still errs on a closed
    socket; and it **drains any carried tail first**, including the undecodable bytes a str `read`'s
    sticky `!"invalid utf-8 …"` refused to deliver, so mixing the two on one socket is lossless.
    `write_bytes` takes a `bytes` (convert a `bytearray` with `bytes.from_iter(ba)`). `timeout_ms` behaves as
    for `read`/`write`.
- `Listener`: `accept(timeout_ms: int? = None) -> Socket!` · `addr() -> str!` · `close() -> None`.
  `close()` from another task wakes a task parked in `accept`; that call returns the error `accept on a
  closed listener` (Go's `Close` cancelling a blocked `Accept`).
- `Socket`/`Listener` are std type names (a module may declare its own `struct Socket`, which shadows
  it). A bare annotation requires `import std.net` (whole-module, or `import Socket from std.net`):
  they are NOT global builtins, like `Shared`/`Executor` (std.concurrency) and `ptr` (std.ffi).

### Iterator cursors & generators
A `.iter()` cursor and a generator value both expose `next() -> T?` and `iter() -> Iterator[T]`
(idempotent: an iterator is its own iterable). See the `Iterator`/`Iterable` protocols and `yield`
in `syntax.md`.

**Re-entrancy.** You cannot resume a generator while it runs: a `.next()` (or a `for`) on the
generator that is *currently executing*, reached from inside its own body, is a recoverable
`generator already running` fault, catchable by `recover:` (Python raises `ValueError: generator
already executing`). It is a fault because a live, non-exhausted generator must never report itself
EXHAUSTED (`None`). A generator whose body **faulted** is *closed*, like Python's: a later `.next()`
answers `None`.
