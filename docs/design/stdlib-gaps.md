# Standard library — open gaps and the binary-carrier standard

Status: open design document, revised **2026-12-12**. [`PROGRESS.md`](../../PROGRESS.md) is the
source of truth for what is scheduled and done. The P1 unit (S1 fs, S2 process, S3 os) shipped on
2026-12-12 and is recorded in §5; what remains here is unscheduled. Current behaviour is owned by the
generated stdlib reference (`chezzi docs std.<module>`, rendered from `std/**/*.chz`); this file lists
only what is missing or inconsistent, so it does not restate a chapter.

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

**Landed 2026-12-05:** `ClientResponse.body` and `ProcResult.stdout`/`.stderr` are `bytes`; `cmd` decodes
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
| select | `wait:` (`docs/reference/concurrency/03-shared-and-timers.md`) |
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
| `Frozen[T]` | Erlang `persistent_term`, Rust `Arc` | owner decision, not built (`docs/design/concurrency-runtime.md:496`) | build once, every task reads in place, no lock | P3 (build when measured) |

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
| priority classes / supervision | out of scope, BEAM-only | `docs/design/concurrency-runtime.md:490` |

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
Go `os/signal`. Priority: **P2, not scheduled** (owner decision 2026-12-12: no OS signals for now).
A handler needs a process-global registration plus a safe wake into the M:N run, so it stays a
design spike when it is picked up.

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
| `LRU[K, V]` | Python `functools.lru_cache`, Rust `lru` | `memoize` is unbounded; an LRU is explicitly out of scope today (`std/collections.chz:15`) | P3 |
| `Trie[K, V]` | Rust `radix_trie` | prefix search | P3 |
| `UnionFind` | Rust `petgraph` | connectivity | P3 |
| `Matrix[T]` | numpy (out of scope) | not a scripting-language need yet | P4 |
| `LinkedList[T]` | Rust `LinkedList` | almost never the right choice | skip |

### 3.2 `std.binary` — remaining work

Do not name it `std.bytes`: a module named `bytes` collides with the builtin type in `bytes.find(...)`
(the std precedent is `std.string`, not `std.str`). `std.binary` is the home.
`bytes`/`bytearray` also have `decode`, `decode_lossy`, `len`, index/slice, `+`, `in`, `copy`,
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

## 4. Module gaps

A row is deleted when it ships. Data structures and text helpers stay in §3; this section owns the
platform surface and the modules that wrap an external format or crate.

### 4.1 P1 — the system surface

Chezzi cannot be a server or a serious CLI tool without these. They are typed wrappers, not a raw
`syscall(number, ...)` module: a syscall number is platform-specific and unsafe, and `std.ffi`
already covers the exotic case. The P1 unit shipped on 2026-12-12 (§5): `std.fs` mutations and
symlinks, `Reader.seek`/`tell`, the full `FileInfo`, `std.process` controls + the `Child` handle, and
the `std.os` queries. The remaining rows are the next P1 work.

| area | missing | ancestor | cost |
|---|---|---|---|
| `std.fs` | `lock`/`try_lock`, `mmap` | Python `os`/`shutil`, Go `os` | medium: both need handles |
| `std.os` | `users`/`groups`, `umask`, `getrlimit` | Python `os`, Go `os` | small/medium |
| `std.net` | **shipped 2026-12-12 (P2 Unit 1):** UDP, Unix-domain sockets, `resolve`, `nodelay`/`keepalive`/`reuseaddr`/`local_addr`/`peer_addr`. Remaining: reverse DNS, `shutdown` | Go `net`, Python `socket` | medium: new handles |
| `std.http` | **shipped 2026-12-12 (P2 Unit 2):** `serve(listener, handler)`, `Request`/`Response`, `text`/`bytes`/`json` — pure Chezzi over `std.net`. Remaining: TLS, keep-alive, chunked bodies, an HTTP client (that is `std.request`) | Go `net/http`, Python `http.server` | large: no new handles (it rides `Listener`/`Socket`) |
| compression | **shipped 2026-12-13 (P2 Unit 4):** one-shot gzip, zlib and raw DEFLATE with a 256 MiB output cap. Remaining: zip, tar, streaming handles | Python `gzip`/`zipfile`/`tarfile`, Go `compress/*` | medium; one-shot is cheap, streaming needs handles |
| `std.crypto` | **shipped 2026-12-13 (P2 Unit 3):** Argon2id (`argon2id`/`argon2id_verify`), PBKDF2-HMAC-SHA-256, ChaCha20-Poly1305 AEAD, constant-time `ct_eq`. Remaining: bcrypt, scrypt, HKDF, AES-GCM | Python `hashlib`/`ssl`, Go `crypto/*` | medium; the one-shot surface needs no handle |
| `std.datetime` | **shipped 2026-12-13 (P2 Unit 5):** a pure-Chezzi TZif reader over `/usr/share/zoneinfo` — `zone(name)`, `Zone.offset_at`, `DateTime.in_zone` → `Zoned` (fields + offset + abbr), `strftime`/`strptime`. Remaining: local wall clock → zone conversion, embedded tzdata (non-Linux) | Python `datetime`/`zoneinfo`, Go `time` | medium; data-heavy, no VM change |

Correctness notes after S1-S3:

- `os.setenv` stays the in-process `Map`; a child gets its environment from `process`'s per-child
  `env` (the S2 route), and does not inherit the virtual map.
- `io.stdin` still has no `read_bytes`; a binary stdin consumer must go through a file. (P2.)
- `FileInfo` now carries `atime`/`ctime`/`uid`/`gid`/`ino`/`dev`/`nlink` (S1).

### 4.2 P2 — next

| area | missing | ancestor |
|---|---|---|
| serialization | YAML, TOML, MessagePack, CBOR (JSON and CSV exist; `std.codec` is the schema derive for scalar fields/payloads) | serde ecosystem |
| testing | table-driven subtests, skip/xfail, benchmark helper | Go `testing`, pytest |
| concurrency | a `Task` arm in `wait:` and `Task.run(f)` (see §2.2) | Rust `JoinHandle`, tokio `select!` |
| ergonomics | receiver forwarders `List.enumerate/zip/any/all/find/flatten/reduce/take/drop` (see `backlog.md`) | Python `list`/`itertools` |
| checksums | `crc32`, `adler32`, `fnv` | Python `zlib.crc32`, Go `hash/crc32` |
| regex | a compiled `Regex` handle, named groups (the per-worker cache exists, the handle does not) | Python `re`, Rust `regex` |
| json | streaming parser, JSON pointer/patch; `json.decode[T: Schema]` waits on one shared `Value` tree (a `json -> codec -> json` cycle) | serde_json, Go `encoding/json` |
| log | structured fields, handlers | Go `slog`, Python `logging` |
| flag | subcommands, required flags, duplicate detection | Go `flag`/`cobra` |
| os | raw argv/env bytes (the current map is deliberately lossy) | Python `os.environb`, Go `os.Environ` |

### 4.3 P3/P4 — long tail

| area | missing | priority |
|---|---|---|
| text | Unicode normalization, grapheme clusters, latin1/utf16 codecs | P3 |
| numeric | `statistics`, decimal/fixed-point, random distributions (`rand.choice`/`shuffle`/`uniform`/`gauss`) | P3/P4 |
| terminal | ANSI/color, progress bars, TTY width | P4 |
| bignum | stays a non-goal | — |

---

## 5. P1 unit (2026-12-12, shipped)

P1 was one unit with three workstreams (owner decision 2026-12-12: no ticket splitting). It merged
on 2026-12-12 with the reference chapters and tests in the same commit.

| workstream | contents | size | why first |
|---|---|---|---|
| S1 | `std.fs` system core: `remove_dir_all`, `symlink`/`readlink`/`link`, `tempfile`/`tempdir`, `Reader.seek`/`tell`, `truncate`, `utime`, and the missing `FileInfo` fields | medium | stateless natives, no new engine concept; unblocks file tools |
| S2 | `std.process` full control: `stdin`, `env`, `cwd`, `timeout_ms`, `kill`, and a `Child` handle with streaming pipes | large | the tool-runner case; one handle |
| S3 | `std.os` queries: `cpu_count`, `which`, `getppid`, `uid`/`gid`, `setenv`/`unsetenv` (real or documented) | small | unblocks CLI tools; no VM change |

**S1/S2/S3 shipped 2026-12-12.** Two surface renames the language forced: `spawn` and `wait` are
keywords, so the handle constructor and reap are `spawn_child` / `wait_child`. The optional controls
are sentinel defaults (`b""`/`{}`/`""`/`0` = unset), because a `T?` argument must be spelled `?x`.
A `Child` pipe read rides the `HostFd` wait (demote), the `Reader`-on-a-FIFO path, not a new park
row.

After S1-S3: `std.net` breadth (UDP, Unix sockets, DNS, socket options) shipped 2026-12-12 (P2
Unit 1), then the `std.http` server (Unit 2), the `std.crypto` password/KDF/AEAD surface (Unit 3,
2026-12-13), the `std.compression` one-shot codecs (Unit 4, 2026-12-13) and the `std.datetime`
timezones (Unit 5, 2026-12-13); the §4.2 tail is next. Batches A-C landed on 2026-12-05; the old
D/E/F batches are replaced by the S-slices above. OS signals are deferred to P2 (owner decision
2026-12-12).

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
- **Answered 2026-12-12:** no OS signals for now; `std.signal` is P2, not scheduled. P1 ships as
  one unit with workstreams S1 fs, S2 process, S3 os queries (§5). `which` returns `path.Path?`;
  `setenv` stays virtual with per-child `env`.
- `BytesLike`: a protocol (recommended, mirrors `PathLike`) or per-function overloads?
- Is a bare `Lock`/`RwLock` wanted even though `Shared`/`RwShared` cover the value case? Recommendation:
  document `Shared` as the mutex and add `Lock` only when a program needs a multi-value guard.
- **Answered 2026-12-12:** network breadth first (shipped as P2 Unit 1), because a server unblocks
  the HTTP-server slice and dogfoods the handles.
