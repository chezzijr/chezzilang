# Standard library — open gaps and the binary-carrier standard

Status: open design document. Nothing here is scheduled work; [`PROGRESS.md`](../../PROGRESS.md) is
the source of truth for what is scheduled and done. Current behaviour is owned by the stdlib reference
([`docs/reference/stdlib/`](../reference/stdlib/01-builtins.md)); this file lists only what is missing
or inconsistent, so it does not restate a chapter.

Priority: **P1** = do first, small and blocking real programs; **P2** = next; **P3** = later;
**P4** = nice to have.

When a row ships: delete the row, update the owning reference chapter in the same commit, and add an
owner row to [`docs/contributing/owners.md`](../contributing/owners.md) if a new fact appears.

---

## 1. The binary-carrier standard (normative)

The library needs one rule for text vs bytes, because the current `_bytes` twins are not applied
consistently at result boundaries.

### 1.1 The rules

1. **`bytes` is the carrier for arbitrary data.** A value that may be non-UTF-8 is `bytes`. `str` is
   only valid UTF-8 text.
2. **A byte-exact result keeps every field.** If an operation can produce binary plus metadata, the
   result struct carries `bytes` fields. A bytes-only shortcut must not be the only way to get the
   data with its status/headers/code.
3. **`bytearray` is a builder only.** Use it to assemble a body or buffer; freeze with
   `bytes.from_iter(ba)` before handing it to an API. A received payload is never a `bytearray`.
4. **No implicit lossy decode at a boundary.** Decoding is either checked
   (`b.decode() -> str!`) or explicitly lossy (`b.decode_lossy() -> str`) for display only. `U+FFFD`
   is never a silent substitute for data.
5. **The un-suffixed name is the primary carrier; a decoded view is explicit.** For a potentially
   binary seam the primary is `bytes`; for a text-only seam the primary is `str`. Keep `_bytes` twins
   where the primary is text, but a twin must not be less capable than its text sibling.
6. **Input positions that accept text or bytes take a `BytesLike` protocol**, mirroring the existing
   path input protocol [`PathLike`](../../std/path.chz) (`protocol PathLike` at `std/path.chz:26`,
   listed by `str`/`bytes`/`bytearray` at `std/prelude.chz:188,270,285`). `str` encodes UTF-8;
   `bytes`/`bytearray` pass or copy. This avoids per-type overloads and the "write a `str` only" shape.

### 1.2 Ancestor evidence

- Python `requests`: `Response.content` is `bytes` (raw) and `Response.text` is the decoded view.
  `subprocess.run(..., capture_output=True)` gives `stdout: bytes` unless `text=True`.
- Go `net/http`: the body is an `io.ReadCloser` (bytes). `os/exec.Cmd.Output()` returns `[]byte`.
- Rust `reqwest`: `Response::bytes()`. `std::process::Output { stdout: Vec<u8>, stderr: Vec<u8>,
  status }`.

The `str`-first result shape is the divergence, not the bytes shape.

### 1.3 Known violations (fix list)

| seam | today | target | files | priority |
|---|---|---|---|---|
| HTTP request body | `post(url, body: str)`, `put`, `patch`, `request(..., body: str, ...)` | `body: BytesLike` (rule 6); a `content_type` default (`text/plain` for `str`, `application/octet-stream` for `bytes`) | `std/request.chz:29-34`, `src/native/request.rs` | P2 |
| subprocess stdin | absent | `run(..., stdin: bytes?)` or a `Cmd` builder | `std/process.chz` | P2 |
| `io.stdin` | `read_line`/`read_all`/`read_char` are text-only; no `read_bytes` | add `read_bytes(n) -> bytes!` (the socket/reader twin) | `std/io.chz`, `src/native/io.rs` | P2 |
| encoding bytes twins | `base64_encode_bytes`/`base64_decode_bytes` are std-alphabet only | add URL-safe bytes twins; keep text twins | `std/encoding.chz` | P3 |
| crypto bytes twins | `md5` has no `_bytes` twin; `sha*_bytes` exist and `hmac_sha256` already takes `bytes` | add `md5_bytes` | `std/crypto.chz` | P3 |

**Landed 2026-12-05:** `Response.body` and `ProcResult.stdout`/`.stderr` are `bytes`; `cmd` decodes
strictly; text is an explicit `.decode()`/`.decode_lossy()`. The surface is young and has no semver
promise, so the change took no compatibility field. Do **not** add a compatibility field (`body_str`)
beside a bytes field later: that is a second carrier and violates rule 2.

---

## 2. Concurrency and parallelism

### 2.1 Already covered — do not add a duplicate

| need | owner today |
|---|---|
| mutex over one value | `Shared[T]` (`std/concurrency.chz:44`) |
| read-write lock over one value | `RwShared[T]` (`std/concurrency.chz:56`) |
| atomic scalar | `AtomicInt` (lock-free int), `Atomic[T]` |
| FIFO queue / hand-over | `Channel[T]` |
| select | `wait:` (`docs/reference/concurrency/04-timer-wait.md`) |
| structured join | `parallel:` nursery |
| background work / pool | `spawn` daemon, `Executor` |
| pub/sub | `Broadcast[T]` (`std/concurrency/broadcast.chz`) |
| cancellation | `cancel.Token` (`std/cancel.chz`) |
| one-shot timer | `time.timer(ms)` |
| one-time init / permits / resettable signal / periodic tick | `std.concurrency.sync` (`Once`, `Semaphore`, `Event`, `Ticker`) |
| thread-safe list/map/set/counter | `std.concurrency.collection` |

### 2.2 Remaining primitives to add

| primitive | ancestor | why it is missing today | shape | priority |
|---|---|---|---|---|
| `cancel.current()` | Go `context` value / Python `current_task` | a running task cannot read its own token; `t.cancel()`/`ex.cancel()` cut a job at its next wait or loop back-edge without it | `cancel.current() -> Token?`; needs a per-fiber token or an opcode, so it is a design spike | P2 |
| `Lock` (bare) | Go `sync.Mutex` | `Shared[T]` guards one value; a multi-value guard has no type. The safe idiom is `Shared`; add `Lock` only on real demand | `new()`, `lock()`, `try_lock() -> bool`, `unlock()`, `with(f)` | P3 |
| `RwLock` (bare) | Go `sync.RWMutex` | as `Lock`, for several values | same as `RwShared` but no payload | P3 |
| `Frozen[T]` | Erlang `persistent_term`, Rust `Arc` | owner decision, not built (`docs/design/concurrency-open.md:21`) | build once, every task reads in place, no lock | P3 (build when measured) |

**Landed 2026-12-05:** `std.concurrency.sync` holds `Once[T]`, `Semaphore`, `Event`, `Ticker` (plain
Chezzi over `Shared`/`Channel`/`time.timer`). `Event` names its blocking method `wait_until_set`
because `wait` is a keyword. The remaining rows need a VM change (`cancel.current`), a real program
(`Lock`/`RwLock`), or a benchmark (`Frozen`).

### 2.3 Deliberately not adding

| item | why not | ancestor rule |
|---|---|---|
| `WaitGroup` | the `parallel:` nursery is the join; a manual `Add`/`Done`/`Wait` can leak or deadlock | structured concurrency is the project rule (`docs/reference/concurrency/01-model.md:270`) |
| `Cond` / condition variable | channels plus `wait:` cover it; Go discourages `sync.Cond` for new code | Go |
| `Barrier` / cyclic barrier | low demand; `Broadcast`/`Channel` can emulate | Python `threading.Barrier` exists, but no program has needed it |
| countdown `Latch` | a `Channel` with N sends (or `Broadcast`) is the idiom | Java `CountDownLatch` |
| `sync.Pool` buffer reuse | `bytearray` + `Shared` is enough until a benchmark shows allocation pressure | Go `sync.Pool` |
| priority classes / supervision | out of scope, BEAM-only | `docs/design/concurrency-open.md:36` |

### 2.4 Missing concurrent data structures

Only `ConcurrentList`, `ConcurrentMap`, `ConcurrentSet`, `ConcurrentCounter` exist. Missing:

| need | workaround today | priority |
|---|---|---|
| concurrent stack (LIFO) | `RwShared[List[T]]` + a closure | P3 |
| concurrent deque | `RwShared[Deque[T]]` | P3 |
| concurrent priority queue | `RwShared[Heap[T]]` | P3 |
| bounded queue with drop-oldest/drop-latest | `Channel(cap)` blocks; no lossy queue | P3 (add `RingBuffer` if a real program needs it) |

Do not add a `ConcurrentQueue`: `Channel[T]` already is the concurrent FIFO.

### 2.5 OS signals (separate gap)

There is no `std.signal` module: a program cannot handle `SIGINT`/`SIGTERM`, ignore a signal, or send
one to another process. This is separate from the sync primitives above. Ancestor: Python `signal`,
Go `os/signal`. Priority: P2 for server programs.

---

## 3. Data structures and algorithms

### 3.1 `std.collections`

Present: `Heap[T]`, `Deque[T]`, `Counter[T]`. Covered by other types: stack (`List.push/pop`), FIFO
queue (`Deque`), priority queue (`Heap`).

| missing | ancestor | why | priority |
|---|---|---|---|
| `BitSet` | Python `int` bit ops / `bitarray`, Rust `bitvec` | compact flags and set algebra | P2 |
| `RingBuffer[T]` | Rust `VecDeque` as a bounded buffer | last-N logs, fixed-size buffers; `Channel(cap)` blocks instead of dropping | P2 |
| `SortedList[T]` | Python `sortedcontainers` | `bisect` + `List` is manual and O(n) per insert | P2 |
| `LRU[K, V]` | Python `functools.lru_cache`, Rust `lru` | `memoize` is unbounded; an LRU is explicitly out of scope today (`std/collections.chz:14`) | P3 |
| `Trie[K, V]` | Rust `radix_trie` | prefix search | P3 |
| `UnionFind` | Rust `petgraph` | connectivity | P3 |
| `Matrix[T]` | numpy (out of scope) | not a scripting-language need yet | P4 |
| `LinkedList[T]` | Rust `LinkedList` | almost never the right choice | skip |

### 3.2 `std.binary` — no module exists

Do not name it `std.bytes`: a module named `bytes` collides with the builtin type in `bytes.find(...)`
(the std precedent is `std.string`, not `std.str`). `std.binary` is the proposed home.
`bytes`/`bytearray` today have `decode`, `decode_lossy`, `len`, index/slice, `+`, `in`, `copy`,
`push`/`pop`/`extend`. **Landed 2026-12-05:** `std.binary` has `find`/`rfind` (carrier), `starts_with`/
`ends_with`, `split`/`rsplit`/`split_at`/`join`, `replace`, `strip`/`lstrip`/`rstrip`,
`strip_prefix`/`strip_suffix`, `hex`/`from_hex`. Remaining:

| group | functions | priority |
|---|---|---|
| convert | `to_int`/`from_int` endian forms (the `int` static methods already exist) | P2 |
| protocol | `varint`/`zigzag`, `read_u8/u16/u32/u64`, `write_*` | P3 |

Free functions first; a method alias needs a `native struct` declaration and a VM arm, so it is a
later step.

### 3.3 `std.iter`

Missing, against Python `itertools` / `more-itertools`:

`zip_longest`, `group_by`, `chunk_by`, `pairwise`, `combinations`, `permutations`, `product`, `scan`,
`sorted`, `partition`, `flat_map`, `tee`, lazy `take_while`/`drop_while`.

**Landed 2026-12-05:** every row above is in `std/iter.chz`. The eager helpers return `List[T]`
(`zip_longest` pads with `None`, `sorted` copies, `partition` returns `(yes, no)`); `scan`/
`pairwise`/`take_while`/`drop_while` are lazy generators. `tee` takes a `List`, because a Chezzi
generator cannot be cloned; materialize with `List.from_iter` first for another iterator.

Priority: P2.

### 3.4 `std.string`

Missing, against Python `str`:

`partition`/`rpartition`, `center`, `zfill`, `is_alpha`/`is_digit`/`is_space`/`is_alnum`, `casefold`,
`expandtabs`, `lstrip`/`rstrip`, `removeprefix`/`removesuffix` (the `strip_*` aliases exist).

**Landed 2026-12-05:** all except `removeprefix`/`removesuffix` are in `std/string.chz`; those two
stay the existing `strip_prefix`/`strip_suffix` (no second name). Documented divergences:
`is_digit` is ASCII-only and `is_alpha` is `upper != lower`, so uncased scripts (CJK) are false;
`casefold` is `upper().lower()`, which matches Python on ASCII and common full folds but not every
codepoint (`ẞ`).

Priority: P3.

---

## 4. Other module gaps

| area | missing | ancestor | priority |
|---|---|---|---|
| compression | gzip, zlib/deflate, zip, tar | Python `gzip`/`zipfile`/`tarfile`, Go `compress/*` | **P1** (HTTP/file work) |
| network | UDP, Unix-domain sockets, DNS, socket options, TLS server, **HTTP server**, WebSocket | Go `net`, Python `socket`/`http.server` | **P1** (servers) |
| process | stdin piping, streaming output, per-child env/cwd, kill | Python `subprocess`, Go `os/exec` | **P1** (same as §1) |
| filesystem | `remove_dir_all` (documented limit), symlink/readlink, tempfile, seek/random access, file locking, mmap | Python `os`/`shutil`, Go `os` | P2 |
| OS | signals, users/groups, kill, raw argv/env (non-lossy) | Python `os`/`signal`, Go `os/signal` | P2 |
| datetime | timezone/DST, `strftime`/`strptime` | Python `datetime`/`zoneinfo`, Go `time` | P2 |
| crypto | password hashing (argon2/bcrypt), symmetric ciphers, KDF, constant-time compare, TLS client config | Python `hashlib`/`ssl`, Go `crypto/*` | **P1 for security**, large scope |
| serialization | YAML, TOML, MessagePack, CBOR | serde ecosystem | P3 |
| text | Unicode normalization, grapheme clusters, latin1/utf16 codecs | Python `unicodedata`, Rust `unicode-*` | P3 |
| regex | compiled `Regex` handle, named-group access | Python `re`, Rust `regex` | P3 |
| json | streaming parser, JSON pointer | serde_json, Go `encoding/json` | P3 |
| log | structured fields, handlers, hierarchical loggers | Go `slog`, Python `logging` | P3 |
| flag | subcommands, required flags, duplicate detection | Go `flag`/cobra | P3 |
| testing | table-driven subtests, skip/xfail, benchmark helper | Go `testing`, pytest | P2 |
| terminal | ANSI/color, progress bars, TTY width | Python `colorama`/`rich` | P4 |
| numeric | decimal/fixed-point, statistics, distributions, linear algebra | Python `decimal`/`statistics`, numpy | P4 (bignum is a non-goal) |

---

## 5. Batches (suggested order)

| batch | contents | size |
|---|---|---|
| A | the binary standard + `Response.body: bytes` + `ProcResult.stdout/stderr: bytes`; docs and tests | small |
| B | `std.concurrency.sync`: `Once[T]`, `Semaphore`, `Event`, `Ticker` — **landed 2026-12-05**; `cancel.current()` remains a design spike | medium |
| C | `std.binary`, `std.iter` and `std.string` — **landed 2026-12-05** (`std.binary` search/split/transform/hex; `std.iter` eager + lazy helpers; `std.string` partition/center/zfill/predicates/casefold/expandtabs/lstrip) | medium |
| D | platform breadth: gzip/zlib, HTTP server, UDP, process stdin/kill, fs symlinks/`remove_dir_all` | large |
| E | security/serialization: password hashing, ciphers, YAML/TOML/MessagePack | large |
| F | ergonomics: compiled regex, JSON pointer, structured log, flag subcommands, test helpers | medium |

Batch A is the first because every later module inherits its rule.

## 6. Adding an item (process)

1. Write the failing Chezzi test (a golden in `tests/chz/stdlib/`); Rust `#[cfg(test)]` only for what
   `assert` cannot express.
2. Implement the smallest change that passes it.
3. Update the owning reference chapter and this file in the same commit; add an `owners.md` row if a
   new fact appears.
4. Run only the affected tests, then the full gate before merge.
5. Pre-commit adversarial review (prosecutor / defender / judge) for anything beyond a typo/rename.

## 7. Open owner questions

- **Answered 2026-12-05:** the breaking P1 change is accepted (no compatibility field); it landed with
  no semver promise.
- `BytesLike`: a protocol (recommended, mirrors `PathLike`) or per-function overloads?
- Is a bare `Lock`/`RwLock` wanted even though `Shared`/`RwShared` cover the value case? Recommendation:
  document `Shared` as the mutex and add `Lock` only when a program needs a multi-value guard.
- Is `std.signal` (OS signals) in scope for the next server milestone, or deferred with the HTTP server?
- Which batch after B: C (binary/iter/string), D (platform), or file tickets for all?
