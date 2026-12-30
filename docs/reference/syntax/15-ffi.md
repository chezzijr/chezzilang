## 12b. Dynamic C-ABI FFI — `extern "lib"`

An `extern "lib" { … }` block lists C functions of a shared library, without bodies. Calls are type-checked.

```chezzi
extern "libm" {
    fn cos(x: float) -> float
}

extern "libc" {
    fn strlen(s: str) -> int
}

print(cos(0.0))        # 1.0
print(strlen("hello")) # 5
```

- The library is loaded when the module starts. A missing library or function is an error then, before any call:
  `cannot load library 'nolib': …`, `symbol 'f' not found in 'libc': …`.
- The block is top-level only.
- An extern fn is a module name like a top-level `fn`: you can export it (`mod.name(...)`, `import name from mod`) and use it
  as a value. It may shadow a builtin (`print`, `ord`), and it may not share its name with
  [another declaration](02-variables-and-types.md#declaring-one-name-twice-at-module-level) of the module.

**Library names.** `libc` and `libm` work on Linux and macOS: each one tries the file names of the platform in order. Any
other name goes to `dlopen` as you wrote it, so a portable name is your job.

| Name | Linux | macOS | Other unix |
|---|---|---|---|
| `libc` | `libc.so.6`, `libc.so` | `libSystem.B.dylib`, `libc.dylib` | `libc.so` |
| `libm` | `libm.so.6`, `libm.so` | `libSystem.B.dylib`, `libm.dylib` | `libm.so` |

**A library inside a package.** Map the name to the file in `chezzi.toml`:

```toml
[libraries]
greet = "native/libgreet.so"
greet.macos = "native/libgreet.dylib"
```

- The path starts at the package root and may not contain `..`. `name.<os>` wins over `name` on that OS. A name that is not
  listed goes to `dlopen` as written.
- Only the `extern` blocks of this package see the mapping. Another package calls your Chezzi functions, not your `.so`.

**A library in another language.** Any language that can export C functions works the same way; C++ and Rust are tested
(`tests/ffi_languages_grid.rs`). Its own types (`std::vector`, `Vec`, `String`) do not cross: export functions that take and
return the C types below, and pass such a value as a [`ptr`](#opaque-handles-ptr).

| | C++ | Rust |
|---|---|---|
| Export a function | `extern "C"` | `#[unsafe(no_mangle)] pub extern "C" fn` |
| A struct that crosses, or whose memory you load | plain fields | `#[repr(C)]` |
| Build | `c++ -shared -fPIC` | `crate-type = ["cdylib"]` |
| An error inside the function | catch every exception | catch a panic (`catch_unwind`) |
| An `owned_str` result | `strdup` | `strdup`, not `CString::into_raw` |

- Without `extern "C"` in C++, or without `no_mangle` in Rust, the name is not there: `symbol 'f' not found in '…'`. Rust with
  `no_mangle` but without `extern "C"` loads, and a call is undefined behaviour.
- An exception or a panic that leaves the function ends the process with SIGABRT. `recover` does not catch it.
- Free a value with a function of the library that made it.
- Stable Rust cannot define a variadic (`...`) function.

### Marshalling

| Chezzi | C | Notes |
|---|---|---|
| `int` | `long` | for another width use [`int8`..`uint64`](#fixed-width-integers-int8uint64) |
| `float` | `double` | an `int` is not converted: `cos(2)` is a type error, write `2.0` |
| `float32` | `float` | from `std.ffi`; the program sees a `float`. A parameter rounds to the nearest C float, a return is exact: `sqrtf(2.0)` is `1.4142135381698608` |
| `bool` | `_Bool` (1 byte) | declare a C function that returns any nonzero `int` as true (`isdigit`) with `-> int`, and test `!= 0` |
| `str` | `const char*` | a `str` that contains a NUL byte is a fault. For a return see [`str` returns](#str-returns-borrowed-owned-nullable) |
| `ptr` | `void*` | a [handle](#opaque-handles-ptr) |
| no `->`, or `-> ()` | `void` | return only |
| a `struct` of these | the struct by value | below |
| `fn(...)` | a function pointer | parameter only, see [Callbacks](#callbacks) |

Any other type (a list, map, set, tuple, enum, generic struct) is an error: `type 'List[int]' is not C-marshallable in extern
fn 'f' (…)`.

A call runs on the calling thread, and other tasks run meanwhile. A cancel, a fault of a child task or an `os.exit` that comes
during the call takes effect when the call returns.

**Structs by value.** The order and the types of the fields give the C layout:

```chezzi
import int32 from std.ffi

struct DivT {              # div_t div(int numer, int denom)
    quot: int32
    rem: int32
}

extern "libc" {
    fn div(numer: int32, denom: int32) -> DivT
}

r := div(17, 5)
print(r.quot, r.rem)       # 3 2
```

- A field is `int`, `float`, `bool`, `ptr`, `int8`..`uint64`, `float32`, or another such struct, to any depth.
- Rejected: a recursive struct (`is recursively defined and cannot be C-marshallable`), a `str` field at any depth (the error
  names the struct and the field), a generic struct (`Pair[int]`), and a struct without fields (`struct 'Empty' has no fields
  and cannot be C-marshallable`).
- The struct may be declared after the `extern` block or in another module, and an alias (`type P = Point`) works too.
- A `bool` field is 1 byte (`_Bool` or `char`). For a C flag of `int` width use `int32` and test `!= 0`.

### C variadic functions (`...`)

A bare `...` as the last parameter declares a C variadic function:

```chezzi
import std.ffi

extern "libc" {
    fn snprintf(buf: ffi.ptr, n: int, fmt: str, ...) -> int
}

buf := ffi.alloc(64)
defer ffi.free(buf)
print(snprintf(buf, 64, "%s-%ld-%.2f", "x", 42, 3.14159))   # 9
print(ffi.load_str(buf))                                    # x-42-3.14
```

The static type of each extra argument picks its C type:

| Chezzi argument | C argument | `printf` format |
|---|---|---|
| `int` | `long` | `%ld` (not `%d`) |
| `float`, also a `float32` result | `double` | `%f`, `%g` |
| `bool` | `int` (0 or 1) | `%d` |
| `str` | `const char*` | `%s` |
| `ptr` | `void*` | `%p` |

- Another type `cannot be passed to a C variadic parameter`. Too few arguments: `'snprintf' expects at least 3 argument(s),
  got 1`.
- A bare `...` is legal only here. An extern fn rejects Chezzi's own `...xs: T`.
- As a value it stays variadic: `f := snprintf` has the type `fn(ptr, int, str, ...) -> int`.
- A variadic fn type (`fn(ptr, ...) -> int`, `fn(...int) -> int`) cannot be the type of a callback.

### Callbacks

A `fn(...)` parameter passes a Chezzi function to C as a function pointer. C may call it until the extern call returns:

```chezzi
extern "libapply.so" {
    fn apply(x: int, f: fn(int) -> int) -> int      # returns f(x) + 1
}

print(apply(10, fn(n: int) -> int: n * n))          # 101
```

- Its parameters are C scalars (`int`, `float`, `bool`, `ptr`, `int8`..`uint64`, `float32`) or `str`. Its return is a C scalar
  or nothing. A struct, a nested callback and a `str` return are not allowed; return a `ptr` for a C buffer.
- A `str` parameter is a copy of the C string. A `NULL` (``callback argument 0 is NULL for a declared `str` parameter``) or
  bytes that are not UTF-8 are a fault, and the callback body does not run.
- **A fault in the callback becomes the fault of the extern call**, and `recover` catches it. (Python's `ctypes` prints it and
  goes on.) C gets a zero from the callback. If C calls it again (`qsort` goes on comparing), no Chezzi code runs, C gets
  zeros, and the first fault is the one you see.
- An unpinned callback stays in memory until the program ends, with its captures. Pass one closure many times, not a new closure
  for each call. Very many different closures end with the fault `cannot allocate a callback trampoline for argument N to
  'f': the FFI closure pool is exhausted`.

**Stored callbacks: `ffi.pin` / `ffi.unpin`.** A few C libraries keep the pointer and call it later (`signal`, GLib/GTK). Pin
such a callback first. C may then call it during a **later extern call on the same thread**:

```chezzi
import std.ffi

extern "libc" {
    fn signal(sig: int, h: fn(int) -> int) -> ffi.ptr
    fn raise(sig: int) -> int
}

h := ffi.pin(fn(sig: int) -> int {
    print("signal", sig)
    return 0
})
signal(10, h)           # C stores the pointer
_ := raise(10)          # signal 10: C calls h during this extern call
ffi.unpin(h)            # C must not call it from here on
```

- `ffi.pin[F](cb: F) -> F` returns the same function and keeps it and its captures in memory until `ffi.unpin[F](cb: F)`.
- A fault in a pinned callback is the fault of the extern call that runs at that moment. The rest is as above.
- These are faults that `recover` catches: `ffi.pin: this callback is already pinned; unpin it before pinning it again`,
  `ffi.unpin: this callback is not pinned`, and one pin used for two C signatures (`pinned callback argument N to 'f' has a
  different C callback signature …`). A value that is not a function is a type error: `ffi.pin: expected a function value,
  found int`.

**A call at a wrong time ends the process** with SIGABRT (status 134) and a message on stderr. `recover` does not catch it, the
last printed lines may be lost, and the checker cannot warn you:

| C calls | Message after `chezzi FFI:` |
|---|---|
| an unpinned callback after its extern call returned | `callback invoked after the extern call that received it returned; stored/cross-thread callbacks are not supported` |
| an unpinned callback from another thread | `callback invoked from a thread other than the one that made the extern call; stored/cross-thread callbacks are not supported` |
| a pinned callback after `ffi.unpin` | `pinned callback invoked after ffi.unpin; the stored pointer is poisoned and cannot be called` |
| a pinned callback outside an extern call of this thread: an asynchronous signal, `atexit`, a C thread | `pinned callback invoked with no active extern call on this thread; pinned callbacks run only during an extern call on the same thread` |

One case is not detected: C calls an unpinned stored pointer while the same closure is active in another extern call on the
same thread. The callback then runs as part of that call.

### C output

**What C writes does not go through Chezzi's stdout.** A `print` writes a whole line at once and faults when the reader is gone
(`stdout closed (broken pipe)`). C keeps its output in its own buffer, so on a pipe it usually comes last, and `io.flush()`
does not change that:

```chezzi
extern "libc" {
    fn puts(s: str) -> int
}

print("chezzi-1")
_ := puts("ffi-2")
print("chezzi-3")
_ := puts("ffi-4")
# on a pipe:  chezzi-1  chezzi-3  ffi-2  ffi-4
```

A lost reader does not stop a loop of C writes: `chezzi run x.chz | head -1` goes on to the end of the loop. So let C return
the string and `print` it. If C must write, check the result, with the exact width: `puts` returns a C `int`, and with
`-> int` its `-1` arrives as `4294967295`, so `if puts(s) < 0` is never true. Declare `-> int32`.

### Opaque handles (`ptr`)

A C library that gives you a handle (`FILE*`, `sqlite3*`) returns a pointer that you pass back. Its type is `ptr`, from
`std.ffi`:

```chezzi
import is_null, ptr from std.ffi

extern "libc" {
    fn fopen(path: str, mode: str) -> ptr
    fn fclose(f: ptr) -> int
}

f := fopen("/dev/null", "r")
if is_null(f) {
    print("open failed")
} else {
    print(fclose(f))       # 0
}
```

- There is one `ptr` type for all handles, so the checker does not see a wrong handle.
- **It is never freed for you.** Call the library's own destroy function, or the handle leaks.
- You can compare two with `==` and `!=`, pass them and return them. There are no methods, fields or arithmetic, and no `ptr`
  from an `int` (`ffi.ptr(3)` is an error).
- A returned `NULL` is not a fault: test it with `is_null(p)`. `null()` makes one.
- It prints as `<ptr null>` or `<ptr>`, never the address. Another task gets the same address.

**Memory behind a `ptr`.** The full list is in `chezzi docs std.ffi`.

| Functions of `std.ffi` | Do |
|---|---|
| `load_int32(p)`, `store_int32(p, v)`, … | read or write one C scalar, for every width |
| `load_str(p)` | copy a C string |
| `load_bytes(p, n)`, `store_bytes(p, data)` | copy a block of bytes |
| `load_int32_at(p, off)`, `store_int32_at(p, off, v)`, … | the same at a byte offset; each function above has this form |
| `alloc(nbytes)`, `alloc_zeroed(nbytes)`, `free(p)` | C `malloc`, `calloc`, `free`; write `defer ffi.free(p)` |

This is as unsafe as C. Only a `NULL` base pointer is a fault that you can catch. Another bad pointer can crash the process, and
a double free, a use after free or an access out of bounds is undefined behaviour.

### The error of a C call: `ffi.errno()`

`ffi.errno()` is the C `errno` of the last extern call of this task. It is set to 0 before each call. Calls of other tasks do not
change it.

```chezzi
import std.ffi
import ptr, int32 from std.ffi

extern "libc" { fn read(fd: int32, buf: ptr, n: int) -> int }

if read(999, ffi.null(), 1) < 0 {
    print("errno {ffi.errno()}")    # errno 9   (EBADF)
}
```

Check the result of the call first: a C function may leave a value in `errno` when it works, too.

### Wait for a library's fd

Many C libraries give you the number of their socket or pipe (`PQsocket` of libpq, `inotify_init`).
`ffi.wait_readable(fd)` and `ffi.wait_writable(fd)` wait until a C call on that fd would not wait. No thread is held, and a
cancel, a fault of a sibling task or `--timeout` ends the wait.

```chezzi
import std.ffi
import ptr, int32 from std.ffi

extern "libc" {
    fn pipe(fds: ptr) -> int32
    fn write(fd: int32, buf: ptr, n: int) -> int
}

p := ffi.alloc_zeroed(8)
defer ffi.free(p)
_ := pipe(p)
r, w := (ffi.load_int32(p), ffi.load_int32_at(p, 4))
print(ffi.wait_readable(r, ?100))     # !timeout   (nothing came within 100 ms)
parallel {
    spawn {
        ffi.wait_readable(r).unwrap()     # returns when the other task writes
        print("data")
    }
    spawn { _ := write(w, p, 1) }
}
```

- The second argument, `timeout_ms`: `None` (the default) waits without end, `?n` waits at most n ms and then gives the error
  `timeout`, `?0` only looks.
- "Ready" includes the end of the data and an error. The C call that follows reports it.
- The library owns the fd: a wait never reads, closes or changes it. The number of an fd that is not open is an error.
- **End every wait before the library closes the fd.** The wait does not see that close, and the other side does not see it
  until the wait ends.
- Any number of tasks may wait on one fd, and all of them wake. One task may take the data first, so use the library's
  non-blocking mode.
- Do not wait on a disk file that has `fcntl` locks: the end of the wait releases them.

A driver in one page: [`tests/golden/ffi/ffi_fd.chz`](../../../tests/golden/ffi/ffi_fd.chz).

### `str` returns: borrowed, owned, nullable

| Return type | C returns | `NULL` |
|---|---|---|
| `str` | a string that C keeps: it is copied, never freed, so a `malloc`'d one leaks | a fault |
| `owned_str` | a `malloc`'d string (`strdup`): it is copied, then freed | a fault |
| `str?` | as `str` (`getenv`) | `None` |
| `owned_str?` | as `owned_str` | `None` |

```chezzi
import owned_str from std.ffi

extern "libc" {
    fn strdup(s: str) -> owned_str
    fn getenv(name: str) -> str?
}

print(strdup("hi"))                  # hi
match getenv("HOME") {
    ?v: print(v)
    None: print("unset")
}
```

- The program sees a plain `str` or `str?`. As a parameter these types are `not C-marshallable`. `owned_str` is legal only in an
  `extern` signature; elsewhere it is `'owned_str' is a return-only extern marshalling type and cannot be used as a general
  type annotation`.
- Every returned string must be UTF-8, or the call faults with the byte offset (an `owned_str` buffer is freed first). For
  other bytes return a `ptr` and use `load_bytes`.
- `owned_str` always uses the `free` of libc. If the string is not `malloc`'d (a static or literal one), it corrupts the heap.
  If no `free` is found, the string leaks.

### Fixed-width integers (`int8`..`uint64`)

A bare `int` is a C `long`. For another width import its name from `std.ffi`:

```chezzi
import int32, uint32 from std.ffi

extern "libc" {
    fn atoi(s: str) -> int32
    fn htonl(x: uint32) -> uint32
}

print(atoi("-1"))             # -1
print(htonl(128))             # 2147483648
```

| Name | C type | Range of a value passed to C |
|------|--------|------------------------------|
| `int8`, `uint8` | `int8_t`, `uint8_t` | -128..127, 0..255 |
| `int16`, `uint16` | `int16_t`, `uint16_t` | -32768..32767, 0..65535 |
| `int32`, `uint32` | `int32_t`, `uint32_t` | -2147483648..2147483647, 0..4294967295 |
| `int64` | `int64_t` | any `int` |
| `uint64` | `uint64_t` | any `int` at runtime, as its bit pattern; a constant may not be negative |
| `float32` | `float` | the finite range of a C float, and NaN and inf |

- In the program each one is a plain `int` (`float32`: a plain `float`). A returned value keeps its value: `int32` gives `-1`,
  `uint32` gives `4294967295` for the same bits. Only a `uint64` above `INT64_MAX` arrives negative (`UINT64_MAX` is `-1`).
- **Import each name that you write**, or use `ffi.int32`: `unknown type 'int32'; import it from std.ffi (…)`. A wrong name is
  `module 'std.ffi' has no member 'int99'`. The import is per module: a struct with an `int32` field works in a module that
  does not import `int32`.
- `import int8 as Byte from std.ffi` works in a signature like `int8`. Without the import, `type int32 = str` is an ordinary
  alias.

**Rule 1: a width type describes the C boundary only.** Write it in the signature of an extern fn (in a callback type there
too) and as the type of a struct field. In every other place (a variable, a normal fn, method or lambda, a type argument such as
`List[int8]` or `int8?`, an alias `type W = int8`) it is ``'int8' describes the C boundary only: write it in an extern fn
signature or a struct field, and use `int` here``.

**Rule 2: a value must fit the width.** Chezzi checks an argument of an extern fn, a struct field (constructor, default, field
store, `json.decode`), an `ffi.store_<w>` argument and the return of a callback. It never wraps a value silently, as `ctypes`
does.

- A **constant** (`300`, `1 << 8`, `127 | (127 + 1)`) that does not fit is a compile error: `constant 300 does not fit int8
  (-128..127)`.
- A **runtime value** that does not fit is a fault that `recover` catches: `value 300 does not fit int8 (-128..127)`.
  `json.decode` returns the text as its error.

**To wrap a value, write `ffi.cast_<w>(v)`:** `ffi.cast_int8(300)` is `44`, `ffi.cast_uint32(-1)` is `4294967295`,
`ffi.cast_float32(1e39)` is `inf`.

`std.ffi` has the limits as constants: `INT8_MIN`, `INT8_MAX` … `INT64_MIN`, `INT64_MAX`, `UINT8_MAX` … `UINT64_MAX` (`-1`,
the bit pattern) and `FLT_MAX`.

### Limits

- **Platforms:** `extern` works on unix, where C `long` is 64 bits. On another platform (Windows) the checker rejects it.
  There are no names such as `c_int` or `c_short`.
- **C must not write through a `str` parameter** (`strtok`): pass a `ptr` from `ffi.alloc`.
- **Memory of `str` arguments:** if a function returns a `ptr` (`strchr`) or takes one (`strtol`), Chezzi keeps the C copy of
  each different `str` argument until the program ends, because C may still point into it.
- **Two tasks can be inside C at the same time.** Functions with static data (`strtok`, `gmtime`, `localtime`, `setlocale`) race
  then: call the thread-safe ones.
- **Not supported:** a callback from another thread, a `str` or `owned_str` field in a struct, a buffer that is freed for you,
  `realloc`, a deallocator of your own, a handle to a Rust value (`Box<dyn Any>`). Design notes:
  [`ffi-and-packaging.md`](../../design/ffi-and-packaging.md) §1b.
