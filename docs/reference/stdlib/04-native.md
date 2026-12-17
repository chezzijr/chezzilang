## 4. Native modules

Each is `import std.<name>` then `name.func(...)`. They are implemented in Rust (`src/native/*.rs`).

### Blocking calls cannot be interrupted

The `std.io` file seams, every `std.fs` syscall, every `std.process` one-shot runner (`cmd`/`_run`/
`_run_args`/`run_bytes`/`run_args_bytes`), `std.os.which`/`username` (a PATH lookup or an NSS query)
and every `std.request` call are **offloaded** to a dirty-pool thread so they never pin an
OS-thread worker. The price: a thread inside one has **no
cancellation checkpoint until the call returns**. A sibling's fault (scope cancel), a `cancel.Token`,
`os.exit` and `chezzi test --timeout` therefore do **not** abort a call already in flight; the halt takes
effect when the call returns. Size the operation itself (`timeout_ms` on `run`/`run_args`, a request
timeout) if you need a bound. A fault of a child of a nursery that the caller owns arrives the same
way: at the return, and the call's result is dropped. The `std.io` stdin readers obey the same rule
(Go's `os.Stdin.Read` and CPython's `input()` are not cancelled either). An `extern` C call obeys it
too: the halt takes effect at the call's return (Go does not interrupt a cgo call either).
`std.process.spawn_child` is engine-intercepted (it allocates the `Child` handle); the handle's pipe
reads/writes ride the host-fd wait (the `Reader`-on-a-FIFO demote), so they hand the runner slot over
and wake on a cancel, like a file pipe.

**Planned:** a cancelled `run`/`run_args` will become killable: a cancelled task will signal the
child's process group instead of waiting it out (design:
[`killable-subprocess.md`](../../design/killable-subprocess.md)). The explicit `timeout_ms` and
`Child.kill` are already available. `std.fs`/`std.io` will stay uninterruptible, as in Go, which
does not cancel file I/O either.

`chezzi test --timeout` therefore reports such a test `TIMED-OUT` **after** it finishes; its message
says `… could not be aborted (a blocking … call has no checkpoint until it returns)`, which tells it
apart from a real abort.

### `std.math`
Functions: `abs`, `floor`, `ceil`, `round`, `pow(base, exp)`, `sqrt`, `sin`, `cos`, `tan`,
`asin`, `acos`, `atan`, `atan2(y, x)`, `exp`, `ln`, `log2`, `log10`, `log(value, base)`.

- `abs` is `abs[T: Num](x: T) -> T` (`int`→`int`, `float`→`float`; `Num` is the pure bundle of the
  arithmetic parts that `int` and `float` list, and only those types satisfy it); the rest take/return
  `float`. `abs` and `sign` are values like
  any generic fn: `[-1, 2].map(math.abs)` is `[1, 2]`, `math.abs[int]` is a `fn(int) -> int`, and an
  unpinned `g := math.abs` is rejected with the instantiate hint (`math.abs[<T>]`), as Go rejects
  `g := Abs`.
- A `float` parameter never accepts an `int` (rule D3, `syntax.md §3`): `sqrt(16)` / `floor(2)` are type
  errors naming `write 1.0 (or x.to_float())`. Write `sqrt(16.0)` / `floor(2.0)`, or `sqrt(i.to_float())` for a
  typed `int` value.
- `math.round` rounds **half away from zero** (`round(2.5)` → `3.0`, `round(-2.5)` → `-3.0`). The `:.0f`
  format spec uses **banker's rounding** (`"{2.5:.0f}"` → `2`, matching Python). Use `math.round` for
  arithmetic and the format spec for display.
- Math is **total IEEE-754**: out-of-domain inputs return `NaN`/`inf` instead of faulting.
  `sqrt(-1.0)`, `ln(-1.0)`, `asin(2.0)` are all `NaN`; `ln(0.0)` is `-inf`. (`abs` on `int` `MIN`
  still overflow-faults: that is integer arithmetic.)
- Predicates (`float -> bool`, IEEE-754 classification): `is_nan(x)`, `is_inf(x)` (±infinity),
  `is_finite(x)` (neither `NaN` nor infinite).
- There is no `math.min`/`math.max`: use `std.cmp`.

Number / integer functions (Python `math` semantics):
- `gcd(a, b) -> int`, `lcm(a, b) -> int`: greatest common divisor / least common multiple.
  `gcd(0, 0)` is `0`; negatives use absolute value (`gcd(-12, 8)` → `4`). `lcm` involving `0` is `0`.
  `lcm` is computed as `|a|/gcd * |b|`; a result that overflows i64 faults (integer, like `abs`).
- `divmod(a, b) -> (int, int)`: the pair `(a / b, a % b)` using Chezzi's own C-style `/` and `%`:
  int `/` **truncates toward zero** and `%` carries the **dividend's** sign, NOT Python's floor
  `divmod`. `divmod(17, 5)` → `(3, 2)`; `divmod(-7, 2)` → `(-3, -1)` (Python gives `(-4, 1)`). `b == 0`
  faults like `a / b`. (A bodied Chezzi fn beside the native decls: the hybrid module form.)
- `sign[T: Num](x: T) -> T`: like `abs` (`int`→`int`, `float`→`float`); returns `-1`/`0`/`1`
  (numpy/Go convention). `sign(0.0)` is `0.0`, `sign(NaN)` is `NaN`.
- `trunc(x: float) -> int`: truncate toward zero; faults on a non-finite or out-of-i64-range input.
  `x.to_int() -> int?` is the total form (`None` there).
- `hypot(x, y) -> float`: `sqrt(x*x + y*y)`. `cbrt(x) -> float`: real cube root (total; `cbrt(-8.0)` → `-2.0`).
- `factorial(n) -> int!`, `comb(n, k) -> int!`, `perm(n, k) -> int!`: return a clean `!e` (never a
  fault) on a bad domain (negative `n`/`k`) or i64 overflow. `factorial` tops out at `20!` (`21!`
  exceeds i64, so it errs). `comb`/`perm` yield `0` when `k > n` (Python), compute in i128 internally,
  and err only when the true result exceeds i64.
- `parse_int_base(s: str, base: int) -> int!`: parse `s` in `base` (`0` or `2..=36`); malformed input
  errs (never faults).
  - `base 0` auto-detects a `0x`/`0o`/`0b` prefix (else decimal; then a leading zero is an error unless
    the value is zero, as CPython `int(s, 0)`: `"017"` errs, `"00"` → `0`). Bases `2`/`8`/`16` also
    accept the matching prefix.
  - A leading `+`/`-` sign is allowed (`parse_int_base("-2a", 16)` → `-42`).
  - Trims surrounding whitespace and accepts PEP-515 single underscores between digits at every base,
    as `str.to_int` does (`parse_int_base("1_0", 10)` → `10`; `parse_int_base("ff_ff", 16)` → `65535`),
    plus ONE underscore right after a base prefix (`parse_int_base("0x_ff", 0)` → `255`,
    `("-0x_ff", 0)` → `-255`; `0x__ff`, `0x_` and a base-16 `_ff` are an `!e`, like CPython `int()`).
  - A well-formed numeral outside i64 fails with `overflows i64 (range
    -9223372036854775808..=9223372036854775807)`.

Constants (all `const`: reassigning `math.PI`, or `import PI from std.math; PI = x`, is a type error
naming them const): `math.PI`, `math.E`, `math.INF` (positive infinity), `math.NAN` (NaN;
`math.NAN != math.NAN`), and the `int` bounds `math.MAX_INT` (`9223372036854775807`, i64::MAX) and
`math.MIN_INT` (`-9223372036854775808`, i64::MIN; the same values `std.ffi`'s `INT64_MAX`/`INT64_MIN`
carry for the C type). Arithmetic past either bound faults
(`integer overflow`), it never wraps. They are `NAME: const T = value` lets in `std/math.chz`.

### `std.io`
The file seams (`read_file`/`write_file`/`read_bytes`/`write_bytes`) are
[uninterruptible while in flight](#blocking-calls-cannot-be-interrupted).

| Function | Signature | Notes |
|----------|-----------|-------|
| `print` | `(s: str) -> None` | stdout + newline. |
| `eprint` | `(s: str) -> None` | stderr + newline. |
| `read_line` | `() -> str?` | Blocking stdin line, newline stripped (`None` at EOF). |
| `read_all` | `() -> str` | Drain **all** remaining stdin to EOF as one `str` (Python `sys.stdin.read()`); `""` at a clean EOF. Shares the one stdin source with `read_line` (a later read then sees EOF). Non-UTF-8 stdin is a **fault**; there is no stdin `read_bytes`. |
| `read_char` | `() -> str?` | Read one Unicode scalar as a 1-char `str` (Chezzi has no `char` scalar); `None` at a clean EOF, a **fault** on a partial/invalid UTF-8 sequence. |
| `flush` | `() -> None` | Flush this process's stdout. In effect a **no-op**: the CLI's stdout is unbuffered (every write, partial line included, is flushed as it is produced) and captured output has nothing to flush. It is the portable idiom, and it never waits on stdout's consumer, so it cannot stall a task. (For real buffering, wrap `stdout()` in `buffered(...)` and call the *Writer*'s `flush()`.) |
| `input` | `(prompt: str) -> str?` | Print the prompt (no newline), flush, read one line. Exactly `print(prompt, end="") + flush + read_line` (`None` at EOF). |
| `isatty` | `() -> bool` | `true` when **stdout** is a real terminal, `false` when piped/redirected (via `std::io::IsTerminal`). Python `sys.stdout.isatty()` / Go `isatty`. Lets a CLI colorize only when not piped. |
| `isatty_stdin` | `() -> bool` | Same, over **stdin**. |
| `isatty_stderr` | `() -> bool` | Same, over **stderr**. |
| `read_file` | `(p: PathLike) -> str!` | Whole file as text (≤ 64 MB; for larger files stream with `open(...)` → `Reader`). **Decodes UTF-8**: a binary file is an `!e` pointing at `read_bytes`. |
| `write_file` | `(p: PathLike, contents: str) -> None!` | Write / overwrite. |
| `read_bytes` | `(p: PathLike) -> bytes!` | Whole file as raw bytes (≤ 64 MB): binary files. |
| `write_bytes` | `(p: PathLike, data: bytes) -> None!` | Write / overwrite raw bytes; no size cap, like `write_file`. |
| `create` | `(p: PathLike) -> Writer!` | Open a **truncating** write handle (create-or-truncate). Unbuffered: see below. |
| `append` | `(p: PathLike) -> Writer!` | Open an **append** write handle (create-if-absent, never truncates). Unbuffered: see below. |
| `stdout` | `() -> Writer` | A fresh write handle over the process stdout sink (same sink as `print`). |
| `stderr` | `() -> Writer` | A fresh write handle over the process stderr sink (same sink as `eprint`). |
| `buffered` | `(w: Writer, size: int = 8192) -> Writer` | Wrap a writer so writes accumulate in-VM and reach the host in **one** call per `flush` / buffer-full / `close` (Go `bufio.NewWriter`; 8 KiB default). |
| `open` | `(p: PathLike) -> Reader!` | Open a **read-only** file handle for line/chunk streaming (past the 64 MB whole-file `read_file` cap). A directory is an `!e` **at the call** (Python `IsADirectoryError`), same message as `read_file`. |

**`Writer`: write-only file / stream handle.** A native handle (like `Socket`). Two openers, not a
mode string (`create` = truncate, `append` = append). Text vs binary is **per call**.
`stdout()`/`stderr()` route through the *same* sink as `print`/`eprint` (never a raw fd), so a
`Writer` over stdout captures and streams identically.

**A `create`/`append` writer is unbuffered, as Go's `os.File`:** each `write` is one write to the
fd, so its bytes are on the fd when the call returns (visible to a second handle, a child process,
a FIFO reader), and `flush()` on it is a no-op. Buffering comes only from `io.buffered(...)` (Go
`bufio.NewWriter`), which batches the fd writes. Many small writes to a plain file writer cost one
syscall each: wrap the writer in `io.buffered` for throughput.

| Method | Signature | Notes |
|--------|-----------|-------|
| `write` | `(data: str) -> int!` | UTF-8-encode + write; returns bytes written. |
| `write_bytes` | `(data: bytes) -> int!` | Write raw bytes; returns bytes written. Byte-exact on **every** backing (a file, `stdout()`/`stderr()`, or a `buffered` chain over either), so `stdout().write_bytes(b"\xff\xfe")` puts `ff fe` on fd 1, matching Python's `sys.stdout.buffer.write` and Go's `os.Stdout.Write`. |
| `flush` | `() -> None!` | Drain a `buffered` writer's in-VM buffer **and** flush every core beneath it (one host/fd write per level). A no-op on a plain `create`/`append` writer (it holds no buffer; a flush is not `fsync`). On a **file**-backed chain (`buffered(create(p))`, nested `buffered` included) an `?v` means the bytes are on the fd: visible to an in-process `io.read_file`, a `process.run` child, a sibling process. Like `fs.atomic_write` this is **not** `fsync`'d: observer visibility, **not** crash/power-loss durability. A no-op on unbuffered `stdout`/`stderr`; on a `buffered(stdout())` writer the drained bytes go to the same background stdout queue as `print`, so `?v` there means *queued*, not *written*. |
| `close` | `() -> None!` | Flush (same full-chain guarantee as `flush`) + close the handle. Use-after-close is a clean `!e`, never a fault. |

- **An explicit `flush()`/`close()` on a file-backed buffered writer always persists** (Python
  `open(p,'wb',buffering=n)` / Go `bufio` semantics), also after a write larger than the buffer,
  which drains mid-write.
- **Flushing/writing *through* a handle whose inner writer is closed is a clean `!e`** naming the inner
  (`the inner writer this buffer drains into is closed`). A flush that persisted nothing never reports
  `?v`, and `close()` does not mask it either. (`w0 := io.create(p)?; w := io.buffered(w0, 8); w0.close()`
  ⇒ `w.flush()` is that `!e`.)
- **Call `flush()` or `close()`: a `buffered` writer that becomes garbage loses its tail** (Go: no
  finalizer flushes a `bufio.Writer`, and `os.File`'s finalizer only closes the fd). A dropped
  writer never writes to an fd: the GC frees its buffer and closes a file it owned, at a
  collection or at the end of the run. A plain `create`/`append` writer holds no bytes to lose.
- **Cross-task write order to one shared `Writer` is unspecified** (Go's `bufio`-not-goroutine-safe
  rule). Each single `write`/`write_bytes` is one atomic critical section, but the *order* of separate
  writes from different tasks is not guaranteed. Join and write from one task if you need order.
- Not supported on a `Writer`: seek / random access (only a `Reader` has `seek`/`tell`).

**`Reader`: read-only file handle.** The read twin of `Writer` (same kind of native handle, opened by
`open(path)`): stream a large file line by line or chunk by chunk (the 64 MB `read_file`/`read_bytes`
cap does not apply).

| Method | Signature | Notes |
|--------|-----------|-------|
| `read_line` | `() -> str?` | **Three** outcomes: one line (ONE trailing `\n`, then ONE `\r`, **stripped**, as Go `bufio.Scanner` and the module-level `read_line()`), `None` at EOF, or a clean **fault** on a mid-read I/O error / non-UTF-8 line, pointing at `read_bytes` (a `T?` cannot carry the error, like `read_file`). The non-UTF-8 fault is **non-destructive**: see the carry rule below. |
| `read_bytes` | `(n: int) -> bytes!` | At most `n` bytes (exactly `n` until a short final chunk); **empty bytes = EOF**; `!e` on closed / I/O. The binary and error-reporting form. `n <= 0` → `?(b"")`. Drains a pending **carry** first, without touching the fd. |
| `seek` | `(offset: int, whence: int = 0) -> int!` | Move the read position and return the new absolute byte position: `whence` 0 = start, 1 = current, 2 = end. A negative offset from the start is `!e`. A **successful** seek discards any undecoded carry, because the fd position changes; a rejected or failed seek leaves the stream (and the carry) untouched. |
| `tell` | `() -> int!` | The position of the next byte this `Reader` will serve. A pending undecoded carry was already pulled off the fd, so it is subtracted from the fd position. |
| `close` | `() -> None!` | Release the fd, and discard any carry. Idempotent; a read after `close` is a clean `!e` (`read_bytes`) / fault (`read_line`), never a panic. |
| `lines` | `() -> Iterator[str]` | **Lazy** line stream: `for ln in r.lines():` (Python `for l in f` / Go `bufio.Scanner` / Rust `BufRead::lines`). A generator over `read_line()`: each line is fetched on demand (the file is **not** snapshotted; an early `break` stops reading), one trailing `\n`, then one `\r`, stripped, ends at EOF. A mid-read non-UTF-8 fault surfaces as in `read_line`, carry included. |

**The non-UTF-8 fault is NON-DESTRUCTIVE.** The reader **carries** the line that `read_line` could not
decode: it keeps the raw bytes, line terminator included, and `read_bytes` returns them **byte-exactly**
as a carry-only *short* read. The fd is not touched until the carry is empty, so `read_bytes(100)`
after the fault yields exactly the failed line, and the *next* `read_bytes` continues the file. Same
rule as `Socket.read`'s carry.
- **Sticky.** While a carry is pending, `read_line` re-decodes it and re-faults; it never skips ahead.
  So `for ln in r.lines():` cannot step over a bad line: drain it with `read_bytes` (or `close`) to make
  progress.
- **Self-healing.** A *partial* `read_bytes` that drains the invalid prefix leaves the rest carried;
  if that remainder decodes, the next `read_line` returns it as the line.
- `close()` discards the carry, and a carry is never served after `close` or after EOF.
- A **mid-line I/O error** carries too: whatever the read delivered before the error stays, so
  `read_bytes` gets it back. That carry is **not** self-healing: an interrupted line is a *truncated*
  one, so `read_line` re-raises the I/O error until you drain the bytes.

Why sticky: on `b"alpha\nbad\xff\xfebytes\ngamma\n"`, CPython 3.14 `open(p,'r')` raises on the
**first** `readline()` (`"alpha"` is lost too) and then returns `''`, a false EOF over `"gamma"`. Go's
`bufio.Scanner` returns the bad line verbatim, which a Chezzi `str` cannot hold. Chezzi returns
`?"alpha"`, then faults, with every byte still recoverable through `read_bytes`.

```chezzi
# /tmp/bin.dat == b"line1\nA\xffB\nline3\n"
r := io.open("/tmp/bin.dat")?
r.read_line()                     # line1
x := recover: r.read_line()       # !stream did not contain valid UTF-8 — read binary files with Reader.read_bytes
r.read_bytes(100)                 # b'A\xffB\n'   <- the refused line, byte-exact
r.read_bytes(100)                 # b'line3\n'
```

- **Cross-task read order on one shared `Reader` is unspecified**: two tasks that read one handle race
  for the file offset (Go's `bufio`-not-goroutine-safe rule). Each single read is one atomic critical
  section; read from one task if you need order.

**Output contract (`chezzi run`).** The CLI **streams**: output appears when it happens (a prompt before
its read; a long-running program prints incrementally; a killed program keeps what it printed; a spawned
task's line is visible before its nursery joins).

- One `print(...)` call is **ONE locked write**, so it is line-atomic: two tasks never garble a single
  `print`'s output. But `print(x, end="")` fragments from two tasks **can** interleave mid-line (as in
  Python).
- Concurrent tasks' prints interleave **nondeterministically**; cross-task order is NOT guaranteed. For
  ordered output from concurrency, **join and print the results yourself** (as in Python/Go/Rust). (The
  per-task buffer + task-order flush belongs to the captured *test-harness* sink, not to user code.)
- stdout and stderr are **locked separately**, so a task's `print` and `eprint` may reorder relative to
  each other (as in Python).
- Output is **unbuffered**: a `print(x, end="")` progress marker appears immediately, without an
  `io.flush()`.
- **Nothing in the program ever waits on stdout's consumer.** A `print` hands the line to a background
  writer thread (one per stream) and returns; `flush` / `read_line` / `input` never wait on that thread
  either. So a slow consumer (`chezzi run x.chz | (sleep 60; cat)`) cannot pin a core worker or starve
  the other tasks.
- **A failed write is not silent.** A closed stdout reader (`chezzi run x.chz | head -1`) makes the
  next `print` raise the ordinary runtime fault `stdout closed (broken pipe)`, so an endless printer
  stops, and the run exits **non-zero** with a trace on stderr (`| head` closes only stdout). Python
  raises `BrokenPipeError` here. The halt fires **only where the program wrote stdout**: the printing
  job faults, and a pool sibling that never printed runs to completion (as CPython's
  `ThreadPoolExecutor` runs every submitted job). A `parallel:`/`spawn` nursery aborts its siblings on
  any fault, broken pipe included (`concurrency.md` §8). A dead stdout does **not** halt via the
  `os.exit` channel, so a *crashing* program under `| head -1` still reports its fault and a non-zero
  code. Any other stdout I/O error (`ENOSPC`, `EIO`) also prints `chezzi run: cannot write stdout: …`.
- A failure on **stderr** is swallowed: it is a diagnostic channel, and a dead `2>` reader is no reason
  to kill a healthy program.
- A stdout fd that is CLOSED at startup (`chezzi run f.chz >&-`) is not an error: the Rust runtime
  reopens fd 0/1/2 on `/dev/null` before `main`, so every `print` succeeds into the void and the run
  exits 0 (CPython does the same).
- **These rules cover the VM's own sink only.** Bytes that an FFI call writes to the descriptor itself
  (`extern "libc": fn puts`) are outside every guarantee here: not line-atomic against `print`, not
  unbuffered, not ordered with it, and invisible to the broken-pipe halt, so a `| head -1` loop of C
  writes never faults. `ctypes` and `cgo` behave the same; see [`syntax.md` §12b](../syntax/15-ffi-and-native-decls.md).

**Input contract (`read_line` / `read_all` / `read_char` / `input`).** stdin is **ONE source, shared
by every task**, like Go's `os.Stdin` and Python's `sys.stdin`. Any task may read it (`spawn:`/
nursery, `Executor.submit`, the entry task); no task gets a false EOF. `read_all` drains the whole
remainder (so a later read in any task sees EOF); `read_char` consumes one scalar at a time.

- A line goes to **exactly one** task: never duplicated, never dropped.
- **Which** task gets a given line is **nondeterministic**: concurrent readers race for lines, as in
  Go/Python. For a deterministic distribution, let the entry task read and fan the lines out over a
  `Channel[str]`.
- `None` means stdin is **exhausted** (a real EOF).
- Concurrent `io.input(prompt)` calls may interleave prompt and answer (as in Python): the prompt
  write and the read are not one atomic unit.
- **A blocked read does not starve other tasks.** `read_line`/`read_all`/`read_char`/`input` are not
  offloaded (they touch host stdio), but the engine demotes the worker for the call and hands its slot
  to a replacement thread, so a runnable sibling runs while a task waits on stdin, even at
  `--threads=1` (as in Go at `GOMAXPROCS=1`). K blocked readers cost K parked OS threads, not K core
  workers.

### `std.os`
| Function | Signature | Notes |
|----------|-----------|-------|
| `args` | `() -> List[str]` | Program args (the positionals after the script path). Decoded **lossily**: see the decoding note. |
| `env` | `(key: str) -> str?` | Environment variable (reads the injected env, see note). |
| `environ` | `() -> Map[str, str]` | ALL environment variables, **sorted by key** (deterministic across runs). Same source as `env`. Keys + values are decoded **lossily**: see the decoding note. |
| `setenv` | `(key: str, value: str) -> None` | Set an env var. `env` and `environ` see it, and it is **visible across tasks** (one env map for all M:N workers, process-global like Python `os.environ` / Go `os.Setenv`). Writes the injected env map, **not** a child's real env; `process.cmd` still inherits the real process env. |
| `getpid` | `() -> int` | Current process id. |
| `getppid` | `() -> int` | Parent process id (`0` on a non-unix target). |
| `cpu_count` | `() -> int` | Logical CPUs available to this process (at least 1; respects affinity/cgroup limits). |
| `which` | `(name: str) -> path.Path?` | Search `PATH` (the injected env) for an executable regular file. A name containing `/` is checked directly. `None` when absent; the result is `path.Path` because a PATH entry can be non-UTF-8. |
| `unsetenv` | `(key: str) -> None` | Remove `key` from the injected env (`env`/`environ` stop seeing it). |
| `uid` / `gid` | `() -> int` | The real user/group id (`0` on a non-unix target). |
| `username` | `() -> str?` | The login name of the real user id (`getpwuid_r`); `None` when the lookup fails. |
| `platform` | `() -> str` | OS name: `"linux"` / `"macos"` / `"windows"` / … (`std::env::consts::OS`). |
| `hostname` | `() -> str?` | System hostname (`None` on the rare `gethostname` syscall failure). |
| `home_dir` | `() -> str?` | User home (`$HOME`; `None` if unset). Unix-focused. **Stays `str`**: unlike `getcwd`/`temp_dir` it reads the injected env map, which is a lossy surface (see the decoding note). |
| `temp_dir` | `() -> path.Path` | System temp directory, as **raw OS bytes** wrapped in a [`path.Path`](06-data-protocols.md#pathpath): `$TMPDIR` need not be valid UTF-8. |
| `getcwd` | `() -> path.Path!` | Current working directory (real process cwd), as **raw OS bytes** wrapped in a [`path.Path`](06-data-protocols.md#pathpath), so a non-UTF-8 cwd round-trips. No type argument, no turbofish. `import std.path` to name the type. |
| `chdir` | `(p: PathLike) -> None!` | Change the **real process cwd** (`!e` on failure). **Process-global**: one cwd for all M:N workers, so a task's `chdir` shifts sibling tasks' relative paths (Python/Go have the same limit). |
| `exit` | `(code: int) -> None` | Hard, uncatchable halt (the checker sees an ordinary call: write `panic("unreachable")` after it where a value or a leave is required, like Go's `os.Exit`), unwinding past any `recover:`. **Does NOT run `defer`s.** The process status is the **low 8 bits** of `code` (`code & 0xff`), like POSIX `exit(3)` / bash / Python / Go: `os.exit(-1)` → **255**, `os.exit(300)` → **44**, `os.exit(0)` → `0`. (It is a *mask*, not a clamp: a negative code must never report SUCCESS.) |

**Env source:** `env` / `environ` / `setenv` read and write the engine's injected env config.
`chezzi run` and `chezzi test` fill it from the real process env; a Rust test harness injects its own. One env map is shared across M:N workers (an `Arc<Mutex<…>>`), so a
`setenv` inside a task is visible to the parent and siblings. A child that `process.cmd` spawns does
**not** see a `setenv` (it inherits the real process env). `getpid` / `platform` / `hostname` /
`home_dir` / `temp_dir` are plain queries.

**Non-UTF-8 argv / env (decoding rule):** the OS hands argv and the environment over as raw bytes,
which need not be valid UTF-8. A Chezzi `str` is UTF-8, so the CLI decodes both **lossily** at startup:
an invalid byte becomes `U+FFFD` (`args()` returns `"A�B"` where the shell passed `A\xffB`). Unlike
Python's `surrogateescape`, this is **not reversible**: the original bytes are gone, and two raw env
keys that decode to the same string collide (last one wins). Hostile bytes **never crash the CLI**.

<a id="pathpath-input"></a>
**`PathLike`: the path INPUT position.** A protocol with one method,
`as_path(self) -> bytes`. `str` / `bytes` / `bytearray` list it in their native declarations;
`path.Path` lists it and writes `as_path`. Every path-taking fn in `std.fs` / `std.io` / `std.os` / `std.path` takes
one, so a raw byte path never has to pass through a `str`, which cannot represent it. (`argv`/`env` are
a separate surface and stay lossy.)

**The CLI never takes a path from a lossy decode.** `U+FFFD` substitution is *not* injective: a raw
path `sc\xffipt.chz` and a real file named `sc\u{FFFD}ipt.chz` decode to the same string, and opening
the alias would run a *different* program. So `run` / `check` / `ast` / `tokens` / `test` **refuse** a
path argument that contains `U+FFFD` (`cannot use '…' as a path — it contains U+FFFD …`, rc=1). The
check is on the character, so a file whose name contains a literal `U+FFFD` is refused too.
**Limit:** you cannot run a script whose *path* is not valid UTF-8 (it fails cleanly, never runs the
wrong file). Support needs `OsString` in the resolver and module graph; see
[`gaps.md`](../../contributing/gaps.md).

### `std.fs`

Every syscall here is [uninterruptible while in flight](04-native.md#blocking-calls-cannot-be-interrupted).

**Every path argument is a [`PathLike`](04-native.md#pathpath-input) and every path RESULT is a
[`path.Path`](06-data-protocols.md#pathpath).** A bare `str` literal works with no annotation and no
turbofish; `bytes`, `bytearray` and `path.Path` work too. The returned `Path` carries the **raw OS
bytes**, so a filename that is not valid UTF-8 round-trips (`fs.exists(fs.list_dir(d)?[0])` is
`true`).

> **Internal byte seam.** Each path-taking native is declared once, `_`-prefixed and typed `bytes`
> (`_exists`, `_list_dir`, `_read_file`, `_getcwd`, …); the public name is a pure-Chezzi wrapper that
> calls `_native(p.as_path())` and wraps a returned path into `path.Path`. A `_` name that a std module
> declares is **internal to std**: the checker hides it from user modules, so
> `import _exists from std.fs` is `module 'std.fs' has no member '_exists'`. The rule covers every std
> module's `_` members, `_` types and `_` methods; a user module's own `_` names are untouched. Call the
> public name.

**Queries:**

- `list_dir(p) -> List[Path]!`: entry names, sorted by raw bytes.
- `exists(p) -> bool` · `is_file(p) -> bool` · `is_dir(p) -> bool` · `size(p) -> int!`.
- `glob(pattern) -> List[Path]!`: Go `filepath.Glob`, with the `filepath.Match` dialect.
  - `*` (any run), `?` (single char), and POSIX character classes `[abc]`/`[a-z]`/`[^abc]`, in **any**
    path component: `fs.glob("a/*/b.txt")` matches `a/x/b.txt`. No recursive `**`, no brace
    expansion, no escape character.
  - Results go directory by directory, each directory's names sorted by bytes: `a/x` comes before
    `a-b/x` (Go). A directory part that matches a file is skipped.
  - A pattern with no wildcard returns itself when the path exists: `glob("a/")` is `["a/"]`,
    `glob("a/..")` is `["a/.."]` (Go and CPython 3.14.7).
  - The directory prefix you wrote is kept byte-exact: `glob("./*.txt")` gives `./x.txt`. CPython
    keeps it the same way; Go cleans it to `x.txt`.
  - `[` is a **metacharacter**: it opens a class. Class rules are Go's: an item may not start with
    `]` or `-`, and a range may not end with one (`[]a]`, `[-a]`, `[a-]` are bad patterns). Negation
    is `[^...]` only; `[!a]` matches `!` or `a`. An inverted range `[c-a]` is valid and matches nothing.
    Two differences from Go: `\` is a literal here, also inside a class (Go's `[\]]` matches `]`;
    here it is the class `[\]` followed by a literal `]`, so it matches the name `\]`). And a byte
    that is not valid UTF-8 is a class item of one byte (`b"[\xff]"`); Go calls it a bad pattern.
  - A malformed `[...]` class in any component is an `!e` carrying `"bad pattern"`, checked **before**
    any directory is read, so the result never depends on whether the directory exists.
  - A pattern with 10000 or more wildcard directory parts is also `!e` `"bad pattern"` (Go's
    CVE-2022-30632 limit: 9999 parts match, 10000 are `syntax error in pattern`).
  - A directory that does not exist, cannot be read, or is not a directory (after the pattern passed
    its check) yields `?([])`, not `!e`. Go 1.26.6 `filepath.Glob` returns `[] err=<None>` for all
    three ("Glob ignores file system errors such as I/O errors reading directories"), and CPython 3.14.7
    `glob.glob` returns `[]`. `fs.walk` is the opposite: it aborts at the first unreadable directory.
  - Matched over **raw bytes**, so an ASCII pattern still matches a non-UTF-8 filename. `?` and a
    class's single character count one **Unicode scalar** where the name is valid UTF-8 (like Go
    `filepath.Match` / Python `fnmatch`), and one byte only for a byte that begins no valid sequence.
  - `*` **matches dotfiles** (Go `filepath.Glob`): `gt/*` over a dir holding `.hidden` + `visible.txt`
    returns both. Python's `glob.glob` excludes dotfiles from a bare `*` unless the pattern starts with
    a dot.
- `canonicalize(p) -> Path!`: resolve symlinks + `.`/`..` against the **real filesystem** to an absolute
  real path. Unlike the lexical `path.normalize` (no I/O), it **requires the path to exist** (`!e` on a
  nonexistent path).
- `stat(path) -> FileInfo!`: read filesystem metadata into a
  `struct FileInfo { size: int, mtime: int, atime: int, ctime: int, mode: int, uid: int, gid: int, ino: int, dev: int, nlink: int, is_dir: bool, is_file: bool, is_symlink: bool }`.
  `size` is bytes; `mtime`/`atime`/`ctime` are Unix-epoch **seconds** (`0` if pre-epoch/unsupported);
  `mode` is the raw unix `st_mode` (permission + type bits); `uid`/`gid`/`ino`/`dev`/`nlink` are the
  unix identity fields (`0` on non-unix). `stat` **follows symlinks** for
  size/mtime/mode/is_dir/is_file (as `stat`/Python `os.stat`); `is_symlink` is separate (so a
  symlink-to-file has `is_file == true` **and** `is_symlink == true`). `!e` on a missing/unreadable path
  (a broken symlink included). `std.fs` **owns** `FileInfo`: read its fields off a returned value with no
  import, but to name the type `import std.fs` (or `import FileInfo from std.fs`).
- `walk(p) -> List[Path]!`: recursively list **every** entry (files + dirs) strictly under `p` as full
  paths, in a **deterministic** order: each directory's entries sorted by name, a directory before its
  children (pre-order). A **symlinked directory is listed but not descended** (cycle guard). `!e` on
  the first unreadable directory, the root or any descendant; the message names that directory, and
  the walk stops there with no partial listing.

**Mutations** (all `None!`: a permission-denied / missing-parent failure is a catchable `!e`, never a
panic):

- `mkdir(path) -> None!`: create a directory **recursively** (like `mkdir -p`: missing parents are
  created, an existing dir is a no-op). An **empty path is an `!e`** (`No such file or directory`).
- `remove_file(path) -> None!`: delete a file (`!e` if missing or a directory).
- `remove_dir(path) -> None!`: delete an **empty** directory; **non-recursive** (`!e` on a non-empty
  dir).
- `remove_dir_all(path) -> None!`: delete a directory and everything under it. A missing path is
  `!e` (deliberately not Go `RemoveAll`'s silent no-op, which would hide a typo).
- `symlink(target, link) -> None!`: create a symbolic link at `link` pointing at `target`
  (Python `os.symlink(src, dst)`). Unix-only; other targets `!e` `"symlink is unix-only"`.
- `readlink(path) -> Path!`: the target of a symbolic link, as raw OS bytes. `!e` when `path` is not
  a symlink.
- `link(src, dst) -> None!`: create a hard link at `dst` for `src`.
- `tempfile(prefix = "chz-", suffix = "") -> Path!` / `tempdir(prefix = "chz-") -> Path!`: create a
  uniquely named empty file or directory in the system temp dir and return its path. The reservation
  is atomic (`create_new`/`create_dir`), so concurrent tasks cannot collide. On unix the entry is
  created **`0600`/`0700`** (the `mkstemp`/`CreateTemp`/`MkdirTemp` rule: the path is for the
  caller's private data). `prefix`/`suffix` must be a bare filename piece: a path separator or `..`
  is `!e`, so the result is always under the temp dir.
- `truncate(path, len: int) -> None!`: set the file length (`len < 0` is `!e`).
- `utime(path, mtime: int) -> None!`: set the modification time to the Unix-epoch second `mtime`.
- `rename(from, to) -> None!`: move/rename a path.
- `copy(from, to) -> None!`: copy a file's contents (file-only; the byte count is dropped). It
  **`!e`s, leaving the file untouched, when `from` and `to` are the SAME FILE**: the same path, or two
  names that reach one inode via a symlink or a hardlink (identity is `dev`+`ino`). Without that check
  the truncating open would wipe the file. Python `shutil.copyfile` raises `SameFileError` and
  coreutils `cp a a` errors the same way.
- `append(path, contents) -> None!`: append a string to a file, creating it if absent and **never
  truncating** (complements `std.io.write_file`, which overwrites).
- `chmod(path, mode: int) -> None!`: set unix permission bits (e.g. `0o755`). **Unix-only** (on a
  non-unix target it `!e`s `"chmod is unix-only"`); `mode` goes to the OS unmasked.
- `atomic_write(path, contents) -> None!`: write `contents` to a temp file in the **same directory** as
  `path`, then `rename` it over `path` (atomic within one filesystem). A concurrent reader sees either
  the old contents or the new, never a half-written file, and an existing target's permission bits are
  kept across the swap. It is **not** `fsync`'d: concurrent-observer atomicity, **not**
  crash/power-loss durability (same as `write_file`).

**Recursive removal:** `remove_dir_all` is the explicit `rm -rf`; `remove_dir` stays empty-only so
the safe form is the default.

### `std.time`
`now() -> int` (Unix epoch seconds, UTC) · `now_ms() -> int` (Unix epoch **milliseconds**, UTC; a wall
clock that can step backwards and is never clamped, so never subtract a `monotonic()` reading from it)
· `monotonic() -> float` (seconds, immune to clock changes) · `sleep_ms(ms: int) -> None` ·
`format(epoch: int) -> str` (`"YYYY-MM-DD HH:MM:SS"`, UTC).
`timer(ms) -> Channel[bool]` (one-shot timeout channel; see `concurrency.md §6c`): `time.timer(ms)`, or
`import timer from std.time` (an alias works, and `f := time.timer` is a function value).

Both `sleep_ms` and a `timer(ms)` `recv` are **continuous cancellation checkpoints**: the runtime owns
the deadline, so a scope cancel (a test's end, `os.exit`) ends the wait at once, and the task still
runs its `defer`s. A pool's `cancel()` only trips the job's `cancel.Token`: the job decides, and a
sleeping job wakes normally. `chezzi test --timeout` uses the same checkpoint and reaches every timer wait,
also one parked in a `parallel:` nursery with no runnable sibling (`concurrency.md` §cancellation
points). **A job parked in a pool's `shutdown()` ends the same way**: `shutdown()` waits on a channel,
so a scope cancel and the `--timeout` deadline wake it.
The wake cannot cross the [uninterruptible in-flight call](04-native.md#blocking-calls-cannot-be-interrupted)
itself: the join unwinds at once, and the child process it waited on runs to completion.

### `std.process`
A child is bounded by its own `timeout_ms` (one-shot `run`/`run_args` or `Child.wait_child`), or by a
`timeout N …` in the command line. `Child.kill` sends `SIGKILL` (unix) / terminates (other targets).

| Function | Returns |
|---|---|
| `cmd(line: str) -> str!` | Run `sh -c <line>` and capture stdout; `!stderr` on non-zero exit (on failure stdout is discarded; use `run` for the full result). Stdout must be valid UTF-8: a non-UTF-8 stream is a clean `!e` naming `run`, never a mangled string. |
| `run(line: str, stdin: bytes = b"", env: Map[str, str] = {}, cwd: PathLike = "", timeout_ms: int = 0) -> ProcResult!` | Run `sh -c <line>` and return `struct ProcResult { stdout: bytes, stderr: bytes, code: int }`. A non-zero exit is a normal `?ProcResult` with `code != 0` (both streams kept); **only a spawn failure** (no such program, permission denied) is `!e`. A signal-killed process reports `code = -1`. |
| `run_args(prog: str, args: List[str], stdin: bytes = b"", env: Map[str, str] = {}, cwd: PathLike = "", timeout_ms: int = 0) -> ProcResult!` | Run `prog` directly with `args` as the argv vector, **NO shell**, so metacharacters in `args` (`$(...)`, `;`, `&&`, …) pass literally and are **injection-safe**. Same `?v`/`!e` contract as `run`. |
| `run_bytes(line: str) -> bytes!` / `run_args_bytes(prog: str, args: List[str]) -> bytes!` | Return the child's stdout **byte-exactly**, on success only. |
| `spawn_child(command: str, args: List[str] = [], env: Map[str, str] = {}, cwd: PathLike = "") -> Child!` | Start `command` with piped stdin/stdout/stderr and return the live `Child` handle. A spawn failure is `!e`. |

**The optional controls are sentinel defaults**, so a call writes the value directly:
`stdin = b""` (no input; the pipe is closed, so the child reads EOF), `env = {}` (keep the inherited
environment; a **non-empty** map REPLACES the whole child environment — it is not a patch),
`cwd = ""` (keep the parent's working directory; an empty path is never a valid cwd), and
`timeout_ms = 0` (no deadline). A positive `timeout_ms` kills the child and returns `!e "timeout"`
without waiting for a surviving **grandchild** to close the inherited output pipes (that output is
discarded). The language spells an optional `T?` value `?x`, so `timeout_ms=50` would need `?50`; the
sentinel form matches `std.request`'s `timeout_ms: int = 0`.

`Child` (`import std.process`): `pid() -> int`, `write_stdin(data: bytes) -> int!`,
`close_stdin() -> None!`, `read_stdout(n: int) -> bytes!`, `read_stderr(n: int) -> bytes!`,
`wait_child(timeout_ms: int = 0) -> ProcResult!`, `kill() -> None!`. Every pipe read is **up to** `n`
bytes (`b""` at EOF), decoded nothing: `bytes` is the carrier. `wait_child` reaps the child and
returns its exit code with **empty** `stdout`/`stderr` (it does not drain the pipes, so read them
first or use one-shot `run`). A `Child` pipe read/write rides the same host-fd wait as a `Reader` on
a FIFO (it demotes the worker rather than pinning it); `spawn_child` itself is a blocking syscall.
**Each pipe has its own lock**, so a task blocked in `read_stdout` does not stop another task's
`write_stdin`, `close_stdin` or `kill`: the interactive pattern (drain stdout in one task, feed stdin
from another) works. `wait_child` and `kill` share the process lock, so a `kill` issued while another
task is inside a `wait_child` takes effect when that wait returns.

**Text vs binary: `ProcResult` is byte-exact; text is an explicit decode.** Both streams are `bytes`
(the binary-carrier standard, [`stdlib-gaps.md`](../../design/stdlib-gaps.md#1-the-binary-carrier-standard-normative)).
Write `r.stdout.decode()` (strict, `str!`) or `r.stdout.decode_lossy()` (display only); the same for
`stderr`. `cmd` is the text convenience and decodes **strictly**: a non-UTF-8 stdout is `!e` naming
`run`, because `cmd` has no place to put both the text and the exact bytes. The
`run_bytes`/`run_args_bytes` twins carry **stdout only** and have no status channel, so their
`?v`/`!e` split is **`cmd`'s, not `run`'s**: **any failed child is `!e`** (message = the child's
stderr, or `command exited with status N` if it wrote none) as well as a spawn failure. `?bytes`
therefore means "the command succeeded and these are its bytes" (the rule `request.get_bytes` uses for
a non-2xx). A command that exits non-zero **and** has meaningful stdout (`grep`, `diff`) belongs on
`run`/`run_args`, which carry `code` + both byte streams.

`std.process` **owns** `ProcResult` and `Child`: read a returned value's fields/methods with no
import, but to name or construct the type (`p: ProcResult`, `c: Child`) import the module
(`import std.process`, then `ProcResult(...)`/`process.ProcResult(...)`, `Child`/`process.Child`; or
`import ProcResult from std.process`). A user `struct ProcResult` (without the import) is your own type.

**Security:** `cmd`/`run` hand `line` to the shell. Never interpolate untrusted input into it
(shell injection); use `run_args`/`spawn_child`.

### `std.rand`
Pseudo-random scalars (SplitMix64 PRNG). `seed(n: int) -> None` (reseed deterministically) ·
`float() -> float` (uniform in `[0, 1)`) · `int(lo: int, hi: int) -> int` (uniform in the half-open
`[lo, hi)`; **faults** `rand.int(lo, hi): hi must be > lo` if `hi <= lo`) · `bool() -> bool`.
The stream seeds itself on first use; call `seed(n)` to make it reproducible. Draws are inline CPU
(not I/O). Generic collection helpers (`shuffle`/`choice`/`sample`) live in `std.iter`: the native
seam carries only scalars, so it cannot return a generic `List[T]`.

**Platform (same source as `crypto`):** the auto-seed reads OS entropy on **every unix**: Linux
`getrandom(2)`, `/dev/urandom` elsewhere (macOS, the BSDs, Android, iOS). Only where that read fails
(a non-unix target, or `/dev/urandom` unreadable) does it fall back to a mix of wall-clock nanos, a
static's address and a process counter, which is guessable. The **auto-seed** never faults (like
CPython's `random`). The draws can: `rand.int(lo, hi)` faults on `hi <= lo`.

**Security:** `std.rand` is **not cryptographically secure** on any platform. The generator is a 64-bit
SplitMix64 whose output function is a bijection, so one observed raw draw recovers the state *and* the
seed and predicts the whole stream in both directions. This carries to `iter.shuffle` / `iter.choice` /
`iter.sample`, which call `rand.int`, and to `std.uuid`'s **seeded** stream (unseeded `uuid.v4()` reads
the OS CSPRNG per call). For a secret (a token, a session id, a shuffle an adversary must not predict)
use `crypto.token_hex(n)` / `crypto.secure_bytes(n)`.

**Limit:** the PRNG state is one process-global, so *concurrent* draws from several tasks interleave
nondeterministically. *Sequential* draws are deterministic once seeded. Draw in one task, or guard
with a `Shared`/lock, when you need reproducibility under concurrency.

### `std.regex`
Results use `struct Match { text: str, start: int, end: int, groups: List[str] }`: **codepoint**
offsets, like Python's `re`, so `subject[m.start..m.end] == m.text` holds on non-ASCII input; `groups`
are capture groups 1..n; a non-participating optional group is `""`.

`is_match(pat, s) -> bool!` · `find(pat, s) -> Match?!` ·
`find_all(pat, s) -> List[Match]!` · `find_all_text(pat, s) -> List[str]!` ·
`replace_all(pat, s, repl) -> str!` · `split(pat, s) -> List[str]!` (`pat` is the pattern, `s` the subject). A bad pattern is
`!e`. Each call takes the pattern as a string; an internal cache holds the compiled form. There is no
compiled `Regex` handle value yet.

`find_all_text` returns the matched text of every `find_all` match (Go's `FindAllString`, Rust's
`find_iter`), about 5x faster than `find_all` plus a `.text` loop over 1M tokens (0.31s vs 1.64s,
release). Unlike Python's `re.findall` it ignores capture groups (`find_all_text(r"(\d+)-(\d+)",
"1-2")` is `?(['1-2'])`, where `re.findall` gives `[('1', '2')]`).

**Write patterns as RAW strings: `r"\d{4}"`, not `"\\d{4}"`.** A normal string always interpolates, but
a hole whose whole text is digits (like `{4}`) renders literally, so `"\\d{4}-\\d{2}"` keeps its
quantifiers: `\d{4}-\d{2}`. A raw string is still the recommended spelling, because it also keeps every
backslash literal.

**The dialect is RE2 (the Rust `regex` crate), not Python's `re`.** The differences, most common first:

- **Replacement is `$1` / `${name}`, Rust-style. Python's `\1` is REJECTED.**
  `replace_all(r"(\d+)-(\d+)", "10-20", r"$2/$1")` → `?'20/10'`; the same call with `r"\2/\1"` → an
  `!e` naming the RE2 form (`'$2'`). A backslash not followed by a digit or `g<` stays literal, so
  `r"\n"` as a replacement produces backslash-n. That is the only way to put a literal backslash in a
  replacement.
- **Argument order is `(pat, s, repl)`**: the *replacement is last*, the reverse of
  `re.sub(pattern, repl, subject)`. Both are `str`, so swapping them type-checks.
- **No lookaround and no backreferences** (RE2 drops them for its linear-time guarantee):
  `r"(?<=a)b"` and `r"(a)\1"` each come back `!"regex parse error: … not supported"`. Rewrite with an
  explicit group + `Match.groups`. **The payoff is no ReDoS**: `"a" * 30 + "b"` against `r"(a+)+$"`
  takes **0.000077 s** here and **86.42 s** in CPython `re`. (Test ReDoS with a non-matching tail:
  against `"a" * 30` alone both are instant.)
- **`split` drops capture groups, Python keeps them**: `split(r"(,)", "a,b")` → `?(['a', 'b'])` where
  `re.split` gives `['a', ',', 'b']`. You may *write* named groups `(?<name>…)`, but there is no
  read-by-name accessor: index `Match.groups` positionally.
- **An empty match next to the previous match is dropped** (RE2/Go/Rust rule): `find_all(r"a*", "baaa")`
  → `['', 'aaa']` where Python gives `['', 'aaa', '']`; `replace_all(r"a*", "baaab", "-")` → `-b-b-` vs
  Python's `-b--b-`; and `a$` does not match before a trailing `\n` (Python's `$` does).
- **`$` takes the LONGEST `[0-9A-Za-z_]` run, so `$1px` names a group called `1px`**, not group 1
  followed by `px`. That group does not exist, so the call errs naming `${1}`. `${1}px` gives
  `?'12px 34px'`, and `$$` is a literal `$`. Go's `regexp.ReplaceAllString` expands an unknown name to
  the empty string; Chezzi errs, as for the backslash form above. An empty `${}` is malformed and stays
  literal text, as in Go (`replace_all(r"(\d+)", "12 34", r"${}")` → `?'${} ${}'`).
