# The runtime interface: what of std is native

**Status:** the path is built. `io.File`, the types of `std.net`, `process.Child`, `std.signal` and `time.timer` use it since
2026-12-27. Every other move in the tables is a proposal, nothing is scheduled.

## 1. The rule

A std function is native only when one of these is true. Chezzi code does the rest.

1. It talks to the OS, the scheduler, the GC or raw memory.
2. It is more than 2x slower in Chezzi. That is measured with a program, never guessed.

Two rules follow from it:

- **Work crosses into Rust per block, never per line or per byte.** `io.BufReader` reads 64 KB, decodes and splits it in
  one native call each, then hands out lines. 1M lines cost the CPU of the Rust version. With several native calls
  for each line it was 8x.
- **A native part stays internal.** It lives in a `std._name` module, which the docs, completion and the import hints
  leave out. The public type is a plain struct on top of it (`struct File` in `std/io.chz`).

## 2. Add a primitive

1. Declare it in the `std/*.chz` file: `native fn local_addr(fd: Fd) -> str!`, with a `#` comment above it.
2. Write the Rust function in `src/native/<module>.rs`. It reads its arguments from `Host` and gives a `NativeRet`.
3. Add its row `(name, fn, Kind)` to `MEMBERS` in the same file. `Kind` says how the engine runs it
   ([code-conventions.md](../contributing/code-conventions.md)).

No op, no method enum and no checker code is needed. Three shapes of result cover the OS work:

| result | example | what the engine does |
|---|---|---|
| a value | `_fd.write` gives an `int` | lowers it |
| a handle | `NativeRet::Fd` from `_fd.open` | makes the one heap object for it |
| "not ready yet" | `NativeRet::Park` from `_fd.recv` | parks the task until the fd is ready to read or to write, as the answer says, then calls the function again |

`Fd` is a handle, never a number. It closes when nobody holds it, and a copy of a closed one cannot name another file.
Any number of tasks may wait on one. A
function that needs a heap value the seam cannot make is a plain `fn` that makes it and hands it over: `time.timer`
makes a `Channel[()]` and calls `_fire_at`.

## 3. Every native function

One row holds the entries of a `MEMBERS` table that have one answer. **stays**: rule 1 or 2 holds. **moves**: Chezzi can
do it on parts that exist, or on the part the row names. **measure**: only speed can keep it native, and nobody has measured
it. The 2x rule decides a move too: a row that says "moves" is measured before the Rust code goes.

| module | entries | answer | why |
|---|---|---|---|
| `std._fd` | `open` `console` `read` `write` `seek` `close` `is_open` `waits` `has_position` `udp_bind` `recv_from` `send_to` `recv` `send` `accept` `connect` `connect_done` `connect_unix` `listen` `listen_unix` `set_nodelay` `set_keepalive` `close_write` `local_addr` `peer_addr` `resolve` | stays | OS; the parts the other types stand on |
| `std._fd` | `process_spawn` `process_spawn_shared` `process_id` `process_ended` `process_signal` | stays | OS. A process is an `Fd` too, and `process_spawn` gives four: the process and our ends of its pipes. A child of `process_spawn_shared` has the program's own streams |
| `std._fd` | `borrow` `ready` | stays | OS: a duplicate of an fd that a C library owns, and a wait on it (`ffi.wait_readable`) |
| `std._fd` | `utf8_prefix` | stays | a loop over the bytes of each text read that ends inside a character |
| `std._signal` | `open` `ignore` `reset` `send` | stays | OS; `open` gives an `Fd` |
| `std.net` | `resolve` | stays | OS (`getaddrinfo` of a host with no port) |
| `std.time` | `now_ms` `monotonic` | stays | OS clock |
| `std.time` | `sleep_ms` `_fire_at` | stays | scheduler. A timer made of a task and a sleep cost at least 65x the CPU and 39x the memory |
| `std.time` | `now` `format` | moves | arithmetic on `now_ms` and on a date |
| `std.io` | `_index_byte` `_last_index_byte` | stays | the block search under the line splitter |
| `std.io` | `isatty` `isatty_stdin` `isatty_stderr` | stays | OS; one function that takes an `Fd` can replace the three |
| `std.io` | `print` `eprint` `flush` | moves | a write to `_fd.console` |
| `std.io` | `read_line` `read_all` `read_char` `_read_stdin` `_buffered_line` `input` | moves | needs stdin as an `Fd` and one shared `BufReader` |
| `std.io` | `_read_file` `_write_file` `_read_bytes` `_write_bytes` | measure | open, read or write, close. They run on the pool now, a `File` on the worker |
| `std.fs` | `_list_dir` `_stat` `_canonicalize` `_chmod` `_mkdir` `_remove_file` `_remove_dir` `_symlink` `_readlink` `_link` `_truncate` `_utime` `_rename` `_copy` | stays | OS, one operation each |
| `std.fs` | `_remove_dir_all` | stays | a walk by path can be sent out of the tree by a symlink swap; the Rust one uses directory fds |
| `std.fs` | `_make_temp_file` `_make_temp_dir` | moves | a name and an open; needs an "only if absent" mode in `_fd.open` |
| `std.fs` | `_exists` `_is_file` `_is_dir` `_size` | moves | fields of `_stat` |
| `std.fs` | `_append` `_atomic_write` | moves | open, write, close; the second also `_chmod` and `_rename` |
| `std.fs` | `_walk` `_glob` `_copy_dir` | moves | `_list_dir` and `_stat` in a loop. `_list_dir` must say what each entry is, else it is one `_stat` more per entry |
| `std.os` | `args` `env` `environ` `setenv` `unsetenv` `_getcwd` `_chdir` `exit` `getpid` `getppid` `uid` `gid` `username` `platform` `hostname` `cpu_count` | stays | OS, or the run's own arguments and environment |
| `std.os` | `home_dir` `_temp_dir` | moves | `env("HOME")`, `env("TMPDIR")`. The second reads bytes, `env` gives text |
| `std.os` | `_which` | moves | a split and a loop; needs one new part, `access(2)` |
| `std._request` | `send` `finish` `start` | stays | the HTTP and TLS crate: a request that holds both bodies, and one that streams them over two pipes. A thread runs it, and the program waits on an `Fd` |
| `std.crypto` | `secure_bytes` | stays | OS random source |
| `std.crypto` | `ct_eq` `pbkdf2_sha256` `argon2id` `argon2id_verify` `aead_seal` `aead_open` | stays | constant time, checked crates |
| `std.crypto` | `sha256` `sha256_bytes` `sha1` `sha1_bytes` `sha512` `sha512_bytes` `md5` `hmac_sha256` | measure | a loop over bytes; expected to stay |
| `std.crypto` | `token_hex` | moves | `secure_bytes` and a hex text |
| `std.compression` | `gzip` `gunzip` `zlib` `unzlib` `deflate` `inflate` | measure | a loop over bits; expected to stay |
| `std.encoding` | `base64_encode` `base64_encode_url` `base64_decode` `base64_decode_url` `base64_encode_bytes` `base64_decode_bytes` `hex_encode` `hex_decode` `url_encode` `url_decode` | measure | a loop over bytes; expected to stay |
| `std._url` | `parse` `join` `with_query` | stays | the `url` crate, which `std._request` uses too; `std.url` is Chezzi over it |
| `std.regex` | `is_match` `find` `find_all` `find_all_text` `replace_all` `split` | stays | the `regex` crate; the match loop runs per character |
| `std.math` | `floor` `ceil` `round` `trunc` `sqrt` `cbrt` `hypot` `pow` `exp` `ln` `log2` `log10` `log` `sin` `cos` `tan` `asin` `acos` `atan` `atan2` | stays | the CPU or the C math library gives the exact bits |
| `std.math` | `abs` `sign` `is_nan` `is_inf` `is_finite` `gcd` `lcm` `factorial` `comb` `perm` `parse_int_base` | measure | plain arithmetic |
| `std.rand` | `seed` `float` `int` `bool` | measure | one shared state under a lock; the generator needs multiplication that wraps, and an `int` faults |
| `std.uuid` | `v4` `uuid_seed` | moves | `secure_bytes` and a format; the seeded stream needs its own generator |
| `std.testing` | `cleanup` `skip` | stays | they act on the running test, which only the engine knows |
| `std.ffi` | `null` `is_null` `alloc` `alloc_zeroed` `free` | stays | raw memory |
| `std.ffi` | `load_X` `load_X_at` `store_X` `store_X_at`, X one of `int` `int8` `int16` `int32` `int64` `uint8` `uint16` `uint32` `uint64` `float` `float32` `bool` `ptr`; `load_str` `load_str_at` `load_bytes` `load_bytes_at` `store_bytes` `store_bytes_at` | stays | raw memory |
| `std.ffi` | `pin` `unpin` | stays | the GC's root table; the engine runs them |
| `std.ffi` | `errno` | stays | a value of the task, taken right after its C call |
| `std.ffi` | `cast_int8` `cast_int16` `cast_int32` `cast_int64` `cast_uint8` `cast_uint16` `cast_uint32` `cast_uint64` `cast_float32` | measure | a mask and a sign; `cast_float32` stays, it rounds to a 32-bit float |

Two std modules have native functions with no `MEMBERS` row. `std.json` (`_parse`, `_stringify`, `_escape`, `_encode`, `_nested`)
compiles to its own op: **stays**, it builds and walks heap values, one call per text. The functions of `std/prelude.chz`
(`print`, `ord`, `chr`, `panic`, `_origin_of`, `_range_cursor`) are the language itself: **stays**.

## 4. Every native type

| type | answer | why |
|---|---|---|
| `Fd` (`std._fd`) | stays | the one OS handle: a file, a socket, a pipe, a child process or a duplicate of a C library's fd; it has no methods. `File`, `Socket`, `Listener`, `UdpSocket` and `Child` are plain structs over it |
| `Match`, `FileInfo` | moves | they hold fields only. A plain struct is enough once a native can fill one |
| `Shared`, `RwShared`, `Atomic`, `AtomicInt` (`std.concurrency`), `Channel` | stays | scheduler and memory order. A `Shared` made of a spin lock in Chezzi cost 2.8x |
| `ptr` (`std.ffi`) | stays | raw memory |
| `List`, `Map`, `Set`, `str`, `bytes`, `bytearray`, `int`, `float`, `bool` | stays | data in the GC heap |
| `T?`, `T!E` (`native enum`) | stays | built into the compiler |

## 5. Order of the next moves

1. Stdin as an `Fd`, then `std.io`'s own functions.
2. The rows of `std.fs`, `std.os`, `std.time`, `std.uuid` and `std.encoding` that say "moves".
   Each is small and needs no other.

## 6. Speed of the parts that moved

User and system CPU against `main` before the change (`cca0c2bb`), median of 3 or 5 runs, 2026-12-27:

| case | cost |
|---|---|
| `File.read_line`, 1M lines of 40 bytes | 1.0x |
| `File.read_line`, lines of 300, 2,000, 5,000 and 50,000 bytes | 1.4x, 1.7x, 2.1x, 2.0x |
| `File`: lines of 1 MB | 3.2x (accepted) |
| `File`: a small write to the console | 2.0x |
| `File`: open, one `read_line`, close | 2.8x (accepted) |
| `File.read_bytes(1)` in a loop | 4.6x (accepted): one read of the OS each, as Go's `os.File` |
| UDP message that is there | 1.6x |
| UDP round trip with a park | 1.1x |
| 200,000 `time.timer` | 1.2x, the same 26 MB |

The same against `6173dbd6`, for the move of the sockets and of `Child` (2026-12-27). Each row is the
median of 5 runs, both binaries in turn.

| case | cost |
|---|---|
| 20,000 round trips of 1, 100 and 4,096 bytes, `read_bytes` | 1.15x, 1.12x, 1.10x |
| the same with `read` (text) | 1.14x, 1.23x, 1.17x |
| 200 MB over a socket in blocks of 64 KB | 1.08x |
| 20,000 connects and accepts | 1.22x |
| 5,000 HTTP requests | 1.17x |
| 200 MB from a child | 0.15x (2.52 s before, 0.37 s after) |
| 1,000,000 lines from a child | 0.52x (2.49 s before, 1.30 s after) |

The same against `05c755ba`, wall time, both binaries in turn, for the calls that a cancel can end
(2026-12-28; the mean of 8 runs for `request.get`, of 6 for `std.process`):

| case | before | now |
|---|---|---|
| `request.get`, a small answer on a kept connection | 153 us | 166 us (1.09x) |
| `request.get`, 60 MB | 76 ms | 69 ms |
| `process.run_args("true", [])` | 609 us | 680 us (1.12x) |
| `process.cmd("true")`, `process.call("true")` | 1608 us, 633 us | 1.0x, 1.02x |
| `process.run_args`, 60 MB of output | 50 ms | 233 ms (accepted: the bytes pass through Chezzi) |
| `import std.process` | 58.5 ms | 55.5 ms |
