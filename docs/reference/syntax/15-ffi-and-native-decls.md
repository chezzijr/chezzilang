## 12b. Dynamic C-ABI FFI — `extern "lib":`

Call C functions in a shared library, with static type-checking. An `extern "lib":` block (indentation,
not braces; `{` is a map literal) lists body-less C signatures. Each becomes a module-global callable,
bound at module init by `dlopen` + `dlsym` and called through `libffi`. A missing library or symbol
fails at startup. An extern fn exports like a top-level `fn` (`mod.name(...)`, `import name from mod`)
and is a first-class value.

> **The library name goes to `dlopen` as written, except the two aliases `libc` / `libm`.** Those try
> a per-platform list in order (Linux: `libc.so.6`/`libc.so`, `libm.so.6`/`libm.so`; macOS:
> `libSystem.B.dylib`/`libc.dylib` or `libSystem.B.dylib`/`libm.dylib`; other unix:
> `libc.so`/`libm.so`), so `extern "libc":` and `extern "libm":` work on Linux and macOS. Every other
> name is platform-specific; choosing a portable name is your job.

**Packaged libraries.** A package can map an `extern` name to a `.so` it ships, instead of a bare
`dlopen` name:

```toml
[libraries]
greet = "native/libgreet.so"
greet.macos = "native/libgreet.dylib"
```

The path is relative to the package root and may not contain a `..` component. `extern "greet":` in
that package binds the absolute path when the module graph is built; `name.<os>` wins over `name`
for the current OS. A name with no entry (`libc`, `libm`, a system library) still goes to `dlopen`
as written. Only the declaring package's `extern` blocks see the mapping: a consumer calls the
package's Chezzi wrapper, never another package's raw `.so`.

```chezzi
extern "libm":
    fn cos(x: float) -> float
    fn sqrt(x: float) -> float

extern "libc":
    fn strlen(s: str) -> int

print(cos(0.0))        # 1.0
print(sqrt(4.0))       # 2.0
print(strlen("hello")) # 5
```

An `extern "lib":` block is top-level only (a parse error inside `if`/`for`/`fn`). An extern fn named
after a builtin (`print`, `int`, `Channel`) shadows it in its module. It is a value, so it follows the
redeclaration rule of a `fn` (§3, "Declaring one name twice at module level"): beside a `struct`, `enum`
or alias of its name it is the value a call reaches.

### Marshalling

| Chezzi | C | Notes |
|---|---|---|
| `int` | `long` | for a fixed-width C int use `int8`..`uint64` (below) |
| `float` | `double` | `cos(2)` is a type error naming `write 1.0` (no int→float, §3) |
| `float32` | `float` | from `std.ffi`; the program sees `float`. A param rounds (`16777217.0` → `16777216.0`, `1e39` → `inf`); a return widens exactly (`sqrtf(2.0)` is `1.4142135381698608`) |
| `bool` | `_Bool` (1 byte) | a pre-C99 predicate that returns any nonzero `int` (`isdigit`) must be bound `-> int` and tested `!= 0` |
| `str` | `const char*` | a `char*` return is copied into a `str`; see `owned_str` and `str?` below |
| `ptr` | `void*` | opaque handle (below) |
| no return / `-> None` | `void` | `None` is return-only |
| a `struct` of these | struct by value | below |

Any other param or return (list/map/set/tuple/enum/generic struct/…) is a *not C-marshallable* error.
A `str`/`bool` where a number is expected is rejected. A call runs on the calling thread and keeps
its runner permit; the watcher hands over the permit of a long call, so other tasks run meanwhile
(Go's sysmon does the same for a cgo call). A cancel, a child's fault or an `os.exit` that arrives
during a call takes effect when the call returns (blocking calls have no cancellation checkpoint
until they return; see `chezzi docs std.io` / `chezzi docs std.fs`).

**Structs by value.** A `struct` as an extern param or return passes a C struct by value. Field order
and types define the C layout; libffi computes size, alignment and offsets for the platform ABI:

```chezzi
# div_t div(int numer, int denom) — returns a small POD struct BY VALUE.
struct DivT:
    quot: int32
    rem: int32

extern "libc":
    fn div(numer: int32, denom: int32) -> DivT

r := div(17, 5)
print(r.quot)   # 3
print(r.rem)    # 2
```

Every field is a C scalar (`int`/`float`/`bool`/`ptr`/`int8`..`uint64`/`float32`) or a C-marshallable
struct, nested to any depth (raylib's `Camera2D` binds directly):

```chezzi
import float32 from std.ffi

struct Vector2:
    x: float32
    y: float32

struct Camera2D:
    offset: Vector2
    target: Vector2
    rotation: float32
    zoom: float32
```

- Rejected: a recursive struct (*is recursively defined and cannot be C-marshallable*), a `str` field at
  any depth (the error names the struct and the field), a generic struct (`Pair[int]`), and a zero-field
  struct (*struct 'Empty' has no fields and cannot be C-marshallable*).
- A `type P = Point` alias works like the struct. The struct may be declared before or after the `extern`
  block, or in another module (`import DivT from core.cdefs`, or `cdefs.DivT` after `import core.cdefs`).
- A `bool` field is a 1-byte `_Bool` (matches C `_Bool` or `char`, not `int`). For an `int`-width C
  flag use `int8`/`uint8` (or `int32`) and test `!= 0`.

### C variadic functions (`...`)

A bare `...` as the last extern param declares a C variadic function; extra args are typed from their
static types:

```chezzi
import std.ffi

extern "libc":
    fn snprintf(buf: ffi.ptr, n: int, fmt: str, ...) -> int

buf := ffi.alloc(64)
defer ffi.free(buf)
print(snprintf(buf, 64, "%s-%ld-%.2f", "x", 42, 3.14159))   # 9
print(ffi.load_str(buf))                                    # x-42-3.14
```

| Chezzi arg | C vararg | `printf` spec |
|---|---|---|
| `int` | `long` | `%ld` (not `%d`) |
| `float` (incl. a `float32` result) | `double` | `%f` / `%g` |
| `bool` | `int` (0/1) | `%d` |
| `str` | `const char*` | `%s` |
| `ptr` | `void*` | `%p` |

- Any other value is *cannot be passed to a C variadic parameter*; too few fixed args is *expects at
  least N argument(s)*.
- The bare `...` is legal only last in an `extern` fn. It differs from Chezzi's `...xs: T`, which an
  extern fn rejects.
- A C variadic read as a value keeps its varargs: `f := snprintf; f(buf, 64, "%s-%ld", "x", 42)`
  passes the varargs as the direct call does. Its type is `fn(ptr, int, str, ...) -> int`.
- A variadic fn type (`fn(ptr, ...) -> int`, `fn(...int) -> int`) is not a C callback type: an
  extern param of that type is *not C-marshallable*.
- Calls use `ffi_prep_cif_var`, so `double` varargs are ABI-correct.

### Callbacks

**Sync callbacks.** A `fn(...)` extern param passes a Chezzi closure to C as a function pointer
that C calls during the extern call. Params must be C scalars (`int`/`float`/`bool`/`ptr`/`int8`..
`uint64`) or a borrowed `str` (`const char*`); no struct or nested callback. The return must be a C
scalar or `None` (as `ctypes.CFUNCTYPE(None, ...)`) — a callback `str`/`owned_str` return is
rejected (use a `ptr` return for a C buffer):

```chezzi
extern "libapply.so":
    # f is a sync callback: C calls it back during apply(), on this thread.
    fn apply(x: int, f: fn(int) -> int) -> int
    fn apply_s(s: str, f: fn(str) -> int) -> int

print(apply(10, fn(n: int) -> int: n * n))   # C runs f(10) -> 100, then returns 100 + 1 = 101
print(apply_s("hello", fn(s: str) -> int: s.len()))   # C runs f("hello") -> 5, returns 6
```

- A callback `str` parameter is a borrowed `const char*`, copied into an owned Chezzi `str` for the
  call (the C buffer is never retained). A `NULL` pointer or non-UTF-8 bytes is a callback fault
  before the callback body runs: C sees a zeroed result and the extern call re-raises the error
  (a NULL reports `callback argument N is NULL for a declared str parameter`; non-UTF-8 reports the
  C-string UTF-8 fault naming the bad byte offset).
- A fault (or panic) in the callback is re-raised as the extern call's error (recoverable; CPython's
  `ctypes` prints it and returns `0`). The callback runs on the calling thread.
- If C calls it again after a fault (`qsort` keeps comparing), the FIRST fault is re-raised; later calls
  run no Chezzi code and return zero. C's loop still runs to its end.

**Stored callbacks: `ffi.pin` / `ffi.unpin`.** An unpinned trampoline is valid only during the extern
call that received it. To let C keep a callback pointer and call it during a **later extern call on
the same thread** (`signal`/`raise`, GLib/GTK, `pthread_cleanup_*`), pin the callback first:

```chezzi
import std.ffi

extern "libc":
    fn signal(sig: int, h: fn(int) -> int) -> ffi.ptr
    fn raise(sig: int) -> int

handler := fn(sig: int) -> int:
    print("signal", sig)
    return 0

h := ffi.pin(handler)   # same fn type as handler
signal(10, h)           # C stores the pinned trampoline pointer
_ := raise(10)          # C calls handler DURING this extern call
ffi.unpin(h)            # release the root; poison the stored pointer
```

- `ffi.pin[F](cb: F) -> F` returns the SAME function value/type, so it is accepted wherever the
  callback parameter is expected. It roots the closure and its captures (the pin table is a GC root)
  until `ffi.unpin`. Pinning an already-pinned callback is a recoverable error:
  `ffi.pin: this callback is already pinned; unpin it before pinning it again`. A non-callable
  argument is rejected by the checker (`ffi.pin: expected a function value, found int`).
- `ffi.unpin[F](cb: F) -> None` removes the root and poisons every trampoline created for that pin
  (the pointer is leaked, never freed, because C may still hold it). Unpinning a callback that is not
  pinned is a recoverable error: `ffi.unpin: this callback is not pinned`.
- A pinned callback runs only when the CURRENT thread has an active extern call (`signal` above fired
  it during `raise`). Its fault (or panic) writes a zeroed C result, and the FIRST fault is stashed
  into the active extern call and re-raised as that call's error.
- One pin has one C callback signature. Reusing the same pin at a parameter with a different callback
  signature is a recoverable error (`pinned callback argument N to 'f' has a different C callback
  signature ...`), not an ABI mismatch.
- Invoking a pinned callback **after `ffi.unpin`** aborts loudly (raw `write(2)` + SIGABRT):

  ```
  chezzi FFI: pinned callback invoked after ffi.unpin; the stored pointer is poisoned and cannot be called
  ```

- Invoking a pinned callback **with no active extern call on the current thread** — an async signal
  while the VM runs, `atexit`, or a C-spawned thread — aborts loudly with a different message:

  ```
  chezzi FFI: pinned callback invoked with no active extern call on this thread; pinned callbacks run only during an extern call on the same thread
  ```

  Buffered stdout is lost on either abort, as on any crash. Cross-thread VM re-entry is still not
  supported: only the same-thread extern door can run a pinned callback.

**An UNPINNED callback that C stores aborts the process.** The trampoline is valid only during the
extern call that received it. If C keeps an unpinned pointer (`signal`, `atexit`, GLib/GTK,
`pthread_cleanup_*`) and calls it later:

```
chezzi FFI: callback invoked after the extern call that received it returned; stored/cross-thread callbacks are not supported
```

A call from another thread, before or after the return, aborts the same way:

```
chezzi FFI: callback invoked from a thread other than the one that made the extern call; stored/cross-thread callbacks are not supported
```

- The message goes to fd 2 and the process dies with SIGABRT (status 134). Buffered stdout is lost, as
  on any crash. The checker cannot catch this: the same `fn(int) -> int` param is correct for `qsort`.
- An UNPINNED trampoline is cached per `(callback identity, C signature, owner thread)` and reused by
  repeated extern calls passing the same closure value, so a hot `qsort` loop allocates one
  trampoline, not one per call. Distinct closure values (for example two closures sharing a body but
  capturing different values) have distinct identities and separate trampolines. The cache roots each
  callback closure and its captures for the run, so it holds one trampoline per distinct `(closure,
  signature, thread)`.
- Pinned callbacks do NOT use that sync cache: each pin gets its own process-lifetime pinned
  trampoline keyed by pin id (one C signature), so a pinned closure's captures are rooted by the pin
  table and released on `ffi.unpin`.
- When an unpinned extern call returns its cached trampoline is disarmed, not freed. Caveat: if C
  invokes a stored unpinned pointer while the same closure is active in another extern call on the
  same thread, the call runs against that active extern call (memory-safe); idle and off-thread
  invocations still abort as above.
- When libffi's closure pool cannot grow (a program creating many distinct callback closures,
  signatures or threads), the call raises the recoverable error `cannot allocate a callback trampoline
  for argument N to 'f': the FFI closure pool is exhausted`.

### C output

**C writes do not go through the runtime's stdout.** A Chezzi `print` is line-atomic, unbuffered, and
faults when the reader closes (`stdout closed (broken pipe)`). A C function writes the fd itself: its
bytes sit in the C library's buffer (block-buffered on a pipe, so they usually appear last), and a
closed reader is invisible (`chezzi run x.chz | head -1` over a loop of C writes runs forever; SIGPIPE
is ignored process-wide). Python `ctypes` and Go `cgo` behave the same.

```chezzi
extern "libc":
    fn puts(s: str) -> int

print("chezzi-1")
_ := puts("ffi-2")
print("chezzi-3")
_ := puts("ffi-4")
# piped:  chezzi-1  chezzi-3  ffi-2  ffi-4   <- NOT source order; io.flush() does not change it
```

To use the runtime's stdout, return the string and `print` it. If C must write, check its return value,
and declare the exact width: `puts` returns a C `int`, and a bare `int` is C `long`, so `-1` arrives as
`4294967295`:

| declared return | `puts`'s value once the reader is gone | `if r < 0` |
|---|---|---|
| `fn puts(s: str) -> int` | `4294967295` | **never fires** |
| `fn puts(s: str) -> int32` | `-1` | fires, at the same write |

```chezzi
import std.io
import int32 from std.ffi

extern "libc":
    fn puts(s: str) -> int32     # C `int` — NOT bare `int`, which is C `long`

fn main():
    i := 0
    while i < 200000:
        if puts("line") < 0:
            io.eprint("stdout is gone, stopped at i={i}")   # the runtime will NOT fault for you
            return
        i = i + 1

main()
```

Under `| head -1` it stops at `stopped at i=1638` (the C library sees the dead pipe when its 4 KiB
buffer first reaches `write(2)`). Declared `-> int`, it runs to 200 000.

### Opaque handles (`ptr`)

A handle-based C library (`FILE*`, `sqlite3*`, a create/use/destroy context) returns a `void*` you pass
back. Declare it `ptr`, imported from `std.ffi` (`import ptr from std.ffi`, or `ffi.ptr` after
`import std.ffi`), also in an `extern` block.

- A `ptr` is untyped (one type for every handle, as `ctypes`), holds no readable data, and is **never
  auto-freed**: call the library's destroy yourself, or it leaks.
- It supports only `==`/`!=` with another `ptr`, and passing/returning. No methods, fields or arithmetic.
- A returned NULL is not a fault. `null()` and `is_null(p)` come from `std.ffi`.
- It prints as `<ptr null>` / `<ptr>`, never the address. A task or a channel gets the address itself.

```chezzi
import null, is_null from std.ffi

extern "libc":
    fn fopen(path: str, mode: str) -> ptr
    fn fclose(f: ptr) -> int

f := fopen("/dev/null", "r")
if is_null(f):              # or: f == null()
    print("open failed")
else:
    print(fclose(f))       # 0 — the FILE* handed straight back; zero-copy
```

`std.ffi` exports the values `null()` / `is_null(p)` and nine width type names: `int8`/`int16`/`int32`/
`int64`/`uint8`/`uint16`/`uint32`/`uint64` and `float32`. Type names are imported per name
(`import int32, uint32 from std.ffi`), like `ptr` and `owned_str`; a module that does not import one
cannot use it, in an annotation or an `extern` signature.

The memory behind a `ptr` is readable and writable with `std.ffi` `load_*`/`store_*` (every C scalar
width plus `load_str`, each with an `_at(p, off)` byte-offset form). `alloc(nbytes)`/`alloc_zeroed(nbytes)`
(libc `malloc`/`calloc`) make a buffer you release with `free(p)` (`defer ffi.free(p)`). This is unsafe
like `ctypes`: a bad pointer segfaults; double-free, use-after-free and out-of-bounds are undefined;
only a NULL base pointer is guarded (recoverable error). A `ptr` cannot be made from an int. See
`chezzi docs std.ffi`.

### `str` returns: borrowed, owned, nullable

A plain `str` return is **borrowed**: the `char*` is copied and never freed (a `malloc`'d return
leaks), and `NULL` is a recoverable fault. Two return-only forms change that:

- **`owned_str`** (`import owned_str from std.ffi`): the C function gives you a `malloc`'d `char*`
  (for example `strdup`). Chezzi copies it and frees it with libc `free`. It is a plain `str` to the
  program. `NULL` still faults.
- **`str?`**: `NULL` becomes `None`; a non-null pointer is a borrowed `?str` (for example `getenv` of an
  unset variable). This is the only way to make a `NULL` return non-fatal.
- **`owned_str?`**: nullable and freed (`NULL` → `None`, nothing freed).

Both are return-only: as a parameter they are *not C-marshallable*. `owned_str` is legal only in an
`extern` signature: `fn f(x: owned_str)` is *'owned_str' is a return-only extern marshalling type and
cannot be used as a general type annotation*.

```chezzi
extern "libc":
    fn strdup(s: str) -> owned_str   # owned malloc'd char* — copied AND freed (no leak)
    fn getenv(name: str) -> str?     # nullable — NULL → None instead of a fault

print(strdup("hi"))                  # hi   (the C buffer is freed after the copy)
match getenv("HOME"):
    ?v: print(v)
    None: print("unset")
```

- **Every `char*` return is UTF-8-validated.** A non-UTF-8 buffer (latin-1, or a pointer into the middle
  of a codepoint) faults with the byte offset, for `str`, `owned_str`, `str?` and `owned_str?` (an
  `owned_str` buffer is freed first). Read binary bytes with `std.ffi`'s `load_uint8_at`.
- `free` is found once with `dlsym("free")`. A custom deallocator is not supported.
- `owned_str` asserts the buffer is `malloc`'d: declaring a static or literal return `owned_str` frees
  memory you do not own and corrupts the heap.

### Fixed-width integers (`int8`..`uint64`)

Bare `int` is C `long`. For a fixed-width C integer, import a width name from `std.ffi`:

```chezzi
import int32, uint32 from std.ffi   # bring the width TYPE names into this module
```

- Without the import: *unknown type 'int32'; import it from std.ffi (`import int32 from std.ffi`)*. A
  bad name: *module 'std.ffi' has no member 'int99'*.
- An alias marshals as its width: after `import int8 as Byte from std.ffi`, `fn f(b: Byte)` passes an
  `int8_t`. `type int32 = …` beside `import int32 from std.ffi` is two declarations of one name;
  without the import, `type int32 = str` is an ordinary alias.
- The import is per module: a struct's `int32` field declared in module A works from module B with no
  import in B, but a bare `int32` written in B needs B's own import.
- To the program each width is a plain `int` (`float32`: a plain `float`). Widths are valid as param and return.

| name | C type | libffi type | as a parameter | as a return |
|------|--------|-------------|----------------|-------------|
| `int8`   | `int8_t`   | `sint8`  | must fit -128..127          | sign-extend i8 → i64  |
| `int16`  | `int16_t`  | `sint16` | must fit -32768..32767      | sign-extend i16 → i64 |
| `int32`  | `int32_t`  | `sint32` | must fit i32                | sign-extend i32 → i64 |
| `int64`  | `int64_t`  | `sint64` | any int                     | i64 (no change)       |
| `uint8`  | `uint8_t`  | `uint8`  | must fit 0..255             | zero-extend u8 → i64  |
| `uint16` | `uint16_t` | `uint16` | must fit 0..65535           | zero-extend u16 → i64 |
| `uint32` | `uint32_t` | `uint32` | must fit 0..4294967295      | zero-extend u32 → i64 |
| `uint64` | `uint64_t` | `uint64` | any int (its bit pattern)   | reinterpret u64 → i64 |

**Rule 1: a width type describes the C boundary only.** Write it only in an `extern` fn's param or
return type (a callback type there too) and in a struct field's own type. Elsewhere it is
``'int8' describes the C boundary only: write it in an extern fn signature or a struct field, and use
`int` here``.

| Position | `int8` written there |
|----------|----------------------|
| extern fn param / return, a callback type inside one | allowed |
| struct field's own type | allowed |
| local / global annotation (`x: int8 = 5`) | error (rule 1) |
| param / return of a normal fn, method, lambda (`fn f(a: int8)`) | error (rule 1) |
| type argument (`List[int8]`, `int8?`, `(int8, int)`, `Map[str, int8]`) | error (rule 1) |
| type alias body (`type W = int8`) | error (rule 1) |

**Rule 2: every store into a width slot is range-checked.** The slots are an extern param, a struct
field (constructor, field store, `json.decode`), an `ffi.store_<w>` store and a callback's return.
Chezzi never wraps silently (Go and Rust reject the same programs; `ctypes.c_int8(300).value` is `44`).

- A **constant** (a literal or a constant expression: `1 << 8`, `127 | (127 + 1)`, `3e38 + 3e38`) is
  untyped until it meets a slot (Go's model). Out of range it is a compile error at an extern argument,
  a struct constructor, a field store, a field default and an `ffi.store_<w>` argument:
  `constant 300 does not fit int8 (-128..127)`, `constant 256 does not fit int8 (-128..127)` for
  `1 << 8`. A non-constant int (`[300].len()`) is not checked at compile time.
- A **runtime value** out of range is a recoverable fault: `value 300 does not fit int8 (-128..127)`, at
  `S(big())`, `s.q = big()` and `s.q += 300` (which is `s.q = s.q + 300`). `json.decode[S]` returns a
  failed result with the same text.
- **`uint64`**: a constant must be `0..INT64_MAX`; at runtime any int passes as its bit pattern, and a
  value above `INT64_MAX` read back from C is negative (`UINT64_MAX` reads as `-1`).
- **`float32`**: a finite value outside the f32 range is a compile error as a constant and a fault at
  runtime; NaN and inf pass.
- A value read back from C is in range by construction; returns are not checked.

**Explicit wrap: `ffi.cast_<w>(v)`** (Go's `int8(v)`, Rust's `v as i8`): `ffi.cast_int8(300) == 44`,
`ffi.cast_uint32(-1) == 4294967295`, `ffi.cast_float32(1e39)` is `inf`. `std.ffi` also declares
`INT8_MIN`/`INT8_MAX` … `INT64_MIN`/`INT64_MAX`, `UINT8_MAX` … `UINT32_MAX`, `UINT64_MAX` (`-1`, the bit
pattern) and `FLT_MAX`.

A field `q: int8` reads as an `int`, and arithmetic on it is plain `int`. A return sign-extends (signed)
or zero-extends (unsigned): `int32` returning `-1` is `-1`; `uint32` returning `0xFFFFFFFF` is `4294967295`.

```chezzi
import int32, uint32, int8, cast_int8 from std.ffi
extern "libc":
    fn atoi(s: str) -> int32      # parse to a C int; -1 sign-extends back to i64 -1
    fn htonl(x: uint32) -> uint32 # unsigned in+out; a high-bit result stays positive
    fn abs(x: int8) -> int8       # signed round-trip

print(atoi("-1"))             # -1
print(htonl(128))             # 2147483648   (0x80000000, zero-extended → positive)
print(abs(cast_int8(255)))    # 1            (255 wraps to -1, then abs); `abs(255)` is a compile error
```

The `std.ffi` type names are `native type` decls in `std/ffi.chz` (`native type ptr`,
`native type int8 = int` … `native type float32 = float`); `native type` is std-only. A std file's
constants are ordinary `NAME: const T = value` lets (`std/math.chz`'s `pi`, `std/ffi.chz`'s `INT8_MAX`).
See [`examples/ffi_int.chz`](../../../examples/ffi_int.chz).

### Limits

- **C `long` width:** bare `int` (i64) is C `long`, 64-bit on LP64 unix. LLP64 (32-bit `long`) is
  unsupported: the checker rejects `extern` there. There are no C-spelling aliases (`c_int`, `c_short`).
- **A `str` argument's C buffer is kept for the life of the program** when the call could return a
  pointer into it (a `ptr` return like `strchr`, or a `ptr` param that may be an out-param like
  `strtol`'s `endptr`). One buffer is kept per distinct text. A C function that **writes** through a
  `str` param (`strtok`) must get an `ffi.alloc`'d `ptr` instead: a kept buffer is restored to its
  original bytes on the next lookup.
- **Extern calls are not serialized** across workers. A non-reentrant C function (`strtok`,
  `gmtime`/`localtime`, `setlocale`, static-buffer APIs) races when several tasks call it.
- **Not supported:** cross-thread callbacks / VM re-entry (they abort, above; same-thread stored
  callbacks work via `ffi.pin`/`ffi.unpin`), a GC-tracked auto-freed buffer type, bulk-copy helpers,
  `realloc`, a custom deallocator, `str`/`owned_str` struct fields, and Rust `Box<dyn Any>` userdata.
  Design notes: [`ffi-and-packaging.md`](../../design/ffi-and-packaging.md) §1b.

## 12c. `native fn` / `native ctor` — universe-builtin signatures in Chezzi (prelude/std-only)

The internal analog of `extern "lib":`. A `native` decl declares the **signature** of a built-in whose
body the engine implements, bound by name. The universe builtins are declared this way in
`std/prelude.chz`, which is linked into every program.

```chezzi
native fn ord(c: str) -> int      # first-class universe FUNCTION
native fn panic(msg: str)         # no `-> ret` → native-controlled/never
native ctor int() -> int          # non-first-class scalar CONSTRUCTOR: the zero value, no parameter
native ctor bytearray() -> bytearray
```

- **`native fn`** declares a first-class function (`f := ord` works). **`native ctor`** declares a
  constructor that is not a value (`f := int` is a type error, as `f := List` is).
- Bodyless and newline-terminated, like an `extern` signature. It compiles to no code.
- Within `native` decls only: an unannotated param accepts anything, and no `-> ret` means
  native-controlled/never (how `panic` diverges). User code has no `any`/`never`.
- Std-only: in a user `.chz` it is *native fn/ctor declarations are only allowed in standard-library
  modules*. Top-level only.
- **Parameters bind like a user fn's.** A call passes them by position or by name, and a parameter
  default must be a literal of the parameter's type (`0`, `"x"`, `true`, `None` for a `T?`, `-1`);
  the build fails otherwise. The build reads the defaults into one table (`NATIVE_DEFAULTS`,
  `src/base/build_methods.rs`): a direct call fills an omitted default at the call site (the
  checker's binder), and a call through a fn value that leaves one out is filled by the callee from
  the same table. So a native never reads "was this argument passed".

The universe builtins `print`, `ord`, `chr`, `panic` (fns) and `int`, `float`, `str`, `bytes`,
`bytearray` (ctors) are declared in `std/prelude.chz`. `print` is
`native fn print(...args: Any, sep: str = " ", end: str = "\n") -> None` (the decl is the checker's
signature; the call still uses dedicated opcodes). The `List`/`Map`/`Set` ctors stay built in.

## 12d. `native struct` — native-type signatures in Chezzi (prelude/std-only)

A body-less `native struct Name:` declares a native type's checker signature (its fields) in Chezzi;
the runtime layout and method dispatch stay native. Std-only and top-level only.

```chezzi
# std/regex.chz — a file-backed, import-gated native module
native struct Match:              # regex.Match's SIGNATURE (fields-only)
    text: str
    start: int
    end: int
    groups: List[str]

native fn find(pat: str, s: str) -> Match?!   # a native MODULE MEMBER
```

- **Methods.** A bodyless `native fn` in the body that takes `self` first is an instance method
  (`native fn read(self, n: int) -> str!`). One with no `self` is a static method, called through the
  type as a user struct's static is (`native fn from_iter[S: Iterable[T]](xs: S) -> List[T]` gives
  `List.from_iter(xs)`); called on a value it is `'from_iter' is a static method of 'List'; call it
  as \`List.from_iter(...)\``. A module-level `native fn` may not take `self`. A `native enum` method
  must take `self` (a native enum has no static methods). This is how `std.net`'s
  `Socket`/`Listener` declare `read`/`write`/`accept`/`close`, and the prelude declares
  `List`/`Set`/`Map.from_iter` and `bytes`/`bytearray.from_iter` / `.zeroed`. The build script
  `src/base/build_methods.rs` generates the `NativeStatic` enum from the static decls; the VM runs
  each variant (`Op::CallNativeStatic`), and the static read as a value (`f: fn(List[int]) ->
  List[int] = List.from_iter`) is a synthesized fn that makes the same call.
- A plain `fn` method with a body is allowed and type-checked, so a native struct can mix native
  methods with Chezzi methods (`std.io`'s `Reader.lines()`, a generator over `read_line()`). A std
  module's top level may mix bodyless `native fn`s and bodied `fn`s too (`std.math`'s `divmod` beside
  native `gcd`/`lcm`), and may `import` other modules.
- A `test` method or a field `= default` in the body is a parse error. A `native enum` rejects a bodied
  method (`native enum methods are not supported`). A native struct with no members uses a sole
  `pass` line, exactly like an empty user struct; `bool` is the prelude's intrinsic-only example.
- **Generic native structs** (`native struct Shared[T]:`) may use their type params in method sigs
  (`native fn get(self) -> T`); each call site substitutes the element type (`Shared[int].set` expects
  `int`). `std.concurrency` declares `Shared[T]`/`RwShared[T]`/`Atomic[T]` and `Executor` this way. A
  method whose type a flat decl cannot express (`RwShared.read`, `submit`) is declared with an
  unannotated closure param and re-typed by the checker.
- **A `native struct` adds methods to an existing reserved type**, never a new nominal type. The
  prelude declares `native struct List[T]` / `Map[K: Hashable, V]` / `Set[T: Hashable]`, whose method
  sigs land on the built-in containers; literals and the empty turbofish ctor (`List[int]()`) stay built in.
  `map`/`filter`/`fold`/`sort_by`/`sort_by_key` are file-backed generics
  (`native fn map[U](self, f: fn(T) -> U) -> List[U]`); the solver recovers a return-position type param
  from a closure argument's body, for user methods too (`Box(3).apply(fn(x): x + 1)` on
  `fn apply[U](self, f: fn(T) -> U) -> U` gives `U = int`). `sort` is
  `native fn sort(self) -> None where T: Comparable`; `sum` is `native fn sum(self) -> T where T: Add`
  plus a numeric check.
- **A protocol list** follows the name and type parameters, as on a user struct (§7):
  `native struct List[T](Iterable[T]):`. It names the std protocols the built-in satisfies; the
  harvest keeps it on the type's signature.
- Std-only: in a user `.chz` it is *native struct declarations are only allowed in standard-library
  modules*; nesting is a parse error.
- **Any file-backed std module** (`std/regex.chz`, `std/math.chz`, `std/io.chz`, `std/os.chz`,
  `std/rand.chz`, `std/fs.chz`, `std/net.chz`, `std/concurrency.chz`) declares its native types and
  functions in-module. The checker reads them as the module's signatures; runtime values stay bound by
  name. `import std.regex` gives `regex.Match` and `regex.find(...)`; `import Match from std.regex` binds
  `Match`. Metadata a decl cannot express (`math.abs`/`sign` numeric polymorphism, hover docs) is added
  by the checker.

## 12e. `native enum` — reserved builtin-enum variant shape in Chezzi (prelude/std-only)

A body-less `native enum Name[T…]:` declares a reserved builtin enum's variant shape. Std-only,
top-level only, and it maps onto an existing reserved type. The only native enums are the two carrier
enums in `std/prelude.chz`:

```chezzi
native enum Carrier[T]:    # the shape of a declaration; the prelude's two are the enums
    Present(T)             # behind `T?` (a value / None) and `T!E` (a value / an error)
    Absent
```

- The body is its variants (ordinary `enum` variant grammar), then optional bodyless `native fn`
  methods with `self` first (variants come first; a self-less or plain `fn` method is a parse error).
  The carrier enums have no methods. Type params work as in an ordinary enum.
- A protocol list after the name and type parameters parses as on `native struct`
  (`native enum Carrier[T](P):`); the carrier enums list none.
- Only the shape is file-backed. `?`, exhaustive `match`, top-level error propagation and
  `?x`/`!e`/`None` construction are built into the compiler, and the checker verifies the decl matches
  its built-in shape. The error carrier is declared with two slots; `T!` → `E = Error` is applied by
  the type resolver.
- Std-only: in a user `.chz` it is *native enum declarations are only allowed in standard-library
  modules*; nesting is a parse error.

## 13. Standard library (v1)

The library reference (every builtin, type method, runtime type and `std.*` module) is generated from
the `std/**/*.chz` declarations: `chezzi docs std` lists the pages and `chezzi docs std.<module>` prints
one module page.

- Always available: `print`, `Range`, the zero values `int()`/`float()`/`str()`, the conversions
  `n.to_float()`/`f.to_int()`/`s.to_int()`, `ord(s)→int` (a 1-character `s`;
  longer or empty faults), `chr(n)→str`, `Set()`/`Set.from_iter(list)`, `panic(msg)`, and the core-type methods.
- Modules: `import std.X`, then `X.func(...)`.
- `Match` (`std.regex`), `ClientResponse` (`std.request`), `Response` (`std.http`) and `ProcResult`
  (`std.process`) belong to their modules. Reading fields of a returned value needs no import; naming
  or constructing the type does. A user `struct Response` is fine without `import std.request` or
  `std.http`; importing the type and declaring a same-named struct is `type 'Response' is already
  defined` (for every import-gated std struct).

---

## Full example

```chezzi
import sqrt from std.math

struct Point:
    x: int
    y: int

    fn dist(self) -> float:
        return sqrt((self.x*self.x + self.y*self.y).to_float())

fn safe_div(a: int, b: int) -> int!:
    if b == 0:
        return !"divide by zero"
    return ?(a / b)

fn main():
    p := Point(3, 4)
    print("dist: {p.dist()}")

    total := 0
    for i in 0..10:
        if i % 2 == 0:
            total += i
    print("even sum: {total}")

    match safe_div(10, 2):
        ?v:  print("div: {v}")
        !e: print("err: {e}")

main()   # no automatic entry point — call it yourself
```
