# Standard library module index

Chezzi's standard library is split across three layers: the global builtins and `std.prelude` (no
import), and the `std.*` modules below (import-gated, `import std.<name>`). A module's API is in the
chapter shown.

## Builtins and runtime

| Module | What it gives you | Reference |
|---|---|---|
| `std.prelude` (builtin) | `print`, container types, `Option`/`Result`, `Channel`, `Range`, `Error` | [01-builtins.md](01-builtins.md), [02-methods.md](02-methods.md), [03-runtime-types.md](03-runtime-types.md) |
| `std.concurrency` | `Shared`, `RwShared`, `Atomic`, `AtomicInt`, `pmap`, `pmap_limited` | [03-runtime-types.md](03-runtime-types.md), [07-cli-concurrency.md](07-cli-concurrency.md) |

## Native modules

| Module | What it gives you | Reference |
|---|---|---|
| `std.math` | math functions and constants | [04-native.md](04-native.md) |
| `std.io` | stdin/stdout, buffered `Reader`/`Writer`, file seams | [04-native.md](04-native.md) |
| `std.os` | args, env, user/host identity, cwd | [04-native.md](04-native.md) |
| `std.fs` | files, directories, stat/walk/glob, atomic write, temp paths | [04-native.md](04-native.md) |
| `std.time` | clocks, `sleep_ms`, `timer`, formatting | [04-native.md](04-native.md) |
| `std.process` | one-shot commands, live `Child` processes and pipes | [04-native.md](04-native.md) |
| `std.rand` | seeded random numbers | [04-native.md](04-native.md) |
| `std.regex` | match/find/replace/split | [04-native.md](04-native.md) |
| `std.net` | TCP, UDP and Unix sockets, DNS resolve | [05-network-http.md](05-network-http.md) |
| `std.request` | HTTP/1.1 client | [05-network-http.md](05-network-http.md) |
| `std.http` | HTTP/1.1 server | [05-network-http.md](05-network-http.md) |
| `std.ffi` | C `extern` calls and raw pointer helpers | [05-network-http.md](05-network-http.md) |
| `std.encoding` | base64, hex, URL/query encoding and parsing | [05-network-http.md](05-network-http.md) |
| `std.crypto` | hashes, HMAC, KDFs, AEAD, constant-time compare | [05-network-http.md](05-network-http.md) |
| `std.compression` | gzip, zlib and deflate codecs | [05-network-http.md](05-network-http.md) |
| `std.uuid` | UUID v4 and seeded UUIDs | [05-network-http.md](05-network-http.md) |

## Pure-Chezzi modules

| Module | What it gives you | Reference |
|---|---|---|
| `std.string` | string helpers | [06-data-protocols.md](06-data-protocols.md) |
| `std.binary` | byte-string helpers | [06-data-protocols.md](06-data-protocols.md) |
| `std.csv` | RFC 4180 CSV parse/format | [06-data-protocols.md](06-data-protocols.md) |
| `std.path` | `Path`/`PathLike` lexical path helpers | [06-data-protocols.md](06-data-protocols.md) |
| `std.datetime` | dates, times, timezones, `strftime`/`strptime` | [06-data-protocols.md](06-data-protocols.md) |
| `std.collections` | `Heap`, `Deque`, `Counter`, bisect/insort helpers | [06-data-protocols.md](06-data-protocols.md) |
| `std.codec` | `Schema` derive, `Value`, `Shape`, `decode`/`encode` | [06-data-protocols.md](06-data-protocols.md) |
| `std.meta` | macro AST types and helpers | [06-data-protocols.md](06-data-protocols.md) |
| `std.ops` | operator and container protocols | [06-data-protocols.md](06-data-protocols.md) |
| `std.convert` | `From`, `TryFrom`, `Into`, `TryInto` protocols | [06-data-protocols.md](06-data-protocols.md) |
| `std.concurrency.collection` | `ConcurrentMap`/`List`/`Set`/`Counter` | [07-cli-concurrency.md](07-cli-concurrency.md) |
| `std.concurrency.sync` | `Once`, `Semaphore`, `Event`, `Ticker`, `memoize1` | [07-cli-concurrency.md](07-cli-concurrency.md) |
| `std.concurrency.executor` | `Executor`, `Task` | [07-cli-concurrency.md](07-cli-concurrency.md) |
| `std.concurrency.broadcast` | `Broadcast`, `Receiver`, `Lagged` | [07-cli-concurrency.md](07-cli-concurrency.md) |
| `std.cmp` | `Eq`, `Comparable`, `Hashable`, `max`/`min`/`clamp` | [07-cli-concurrency.md](07-cli-concurrency.md) |
| `std.flag` | Go-style CLI argument parsing (`FlagSet`) | [07-cli-concurrency.md](07-cli-concurrency.md) |
| `std.duration` | first-class time spans | [07-cli-concurrency.md](07-cli-concurrency.md) |
| `std.log` | leveled logging | [07-cli-concurrency.md](07-cli-concurrency.md) |
| `std.iter` | list/iterator helpers, random sampling | [07-cli-concurrency.md](07-cli-concurrency.md) |
| `std.json` | JSON parse/stringify | [07-cli-concurrency.md](07-cli-concurrency.md) |
| `std.cancel` | cooperative `Token` and timeouts | [07-cli-concurrency.md](07-cli-concurrency.md) |

## Moved modules

These names were folded into larger modules; update imports:

| Former module | Now |
|---|---|
| `std.experiment` | `std.codec` (`Value`, `Shape`, `ShapeField`, `ShapeVariant`, `value_of`, `json_of_value`) |
| `std.concurrency.pmap` | `std.concurrency` (`pmap`, `pmap_limited`) |
| `std.bisect` | `std.collections` (`bisect_left`, `bisect_right`, `bisect`, `insort_left`, `insort_right`) |
| `std.memoize` | `std.concurrency.sync` (`memoize1`) |
