## Standard library

The library surface (global builtins, methods on the built-in types, the runtime types, the native
`std.*` modules written in Rust and the pure-Chezzi `std.*` modules) is generated from the
`std/**/*.chz` declarations: `chezzi docs std` prints the module index and `chezzi docs std.<module>`
prints one module page. In short:

- **Builtins (no import):** `print`, `Range`, the zero values (`int()`/`str()`/`float()`/`bool()`), `ord`/`chr`,
  the container constructors, `panic(msg)`, and the core-type methods (`s.upper()`, `xs.push()`,
  `m.get()`, `set.insert()`).
- **Native modules** bind Rust functions through the FFI seam (see [Native FFI](#native-ffi)):
  `std.math`, `std.io`, `std.os`, `std.fs`, `std.time`, `std.process`, `std.rand`, `std.regex`,
  `std.net`, `std.http`, `std.ffi`, `std.encoding`, `std.crypto`, `std.compression`,
  `std.uuid`, `std.testing`, `std.concurrency`.
- **Pure-Chezzi modules** are `.chz` files under `std/`: `std.string`, `std.signal`, `std.request`, `std.binary`, `std.csv`,
  `std.path`, `std.datetime`, `std.collections`, `std.codec`, `std.meta`, `std.ops`, `std.convert`,
  `std.concurrency.*`, `std.cmp`, `std.duration`, `std.flag`, `std.log`, `std.iter`, `std.json`, `std.cancel`.

## Numeric semantics

**Integers.** The one integer type is `i64`. Every overflow is a *recoverable panic*
(`"integer overflow in <op>"`, catchable by `recover`), never a silent wrap and never a host crash:
arithmetic (`+ - * /`), left shift (`<<`, when a significant bit is shifted out), negation,
`MIN / -1`, `math.abs(MIN)`, and integer `List.sum()` (checked add). `%` never overflows: `MIN % -1`
is `0` (as in Go and Python), because a true remainder always fits the dividend's range. Integer `/`
and `%` by zero fault. A constant int expression that always faults is a type error at `chezzi check`,
with the run-time text: an overflow (`9223372036854775807 + 1`), `1 / 0`, `1 % 0` and `1 << 64`. A
constant divisor of zero, or a constant shift amount outside `0..64`, is a type error
whatever the int left operand is: `x / 0`, `x % 0`, `x << 64`, `x >> -1`, and each compound form
(`x /= 0`, `x <<= 64`). Go and rustc reject the same forms. A float left operand (`1.5 / 0`, `1.0 / 0.0`)
stays legal. A generic `T: Div` and a type with a `div` hook divide only by their own type, so `x / 0` is a
type error there too (`cannot apply / to T and int`). A divisor or shift amount that is
not a constant faults at run time, and `recover` catches it.
`a.checked_add(b)`, `checked_sub`, `checked_mul`, `checked_div`, `checked_rem`, `checked_shl`, `checked_shr`
and `a.checked_neg()` give an `int?`: the operator's value, or `None` where the operator faults
(`1.checked_div(0)`, `1.checked_shl(64)`). Integer `/` truncates toward zero and `%`
takes the dividend's sign.

**Floats are total IEEE-754.** A `float` op *never* faults: `1.0/0.0` is `inf`, `-1.0/0.0` is `-inf`,
`0.0/0.0` and `5.0%0.0` are `NaN`, and `math.sqrt(-1.0)` is `NaN`. `inf`/`NaN` are ordinary values;
inspect them with `math.is_nan` / `math.is_inf` / `math.is_finite`. Converting a non-finite float to `int`
gives `None` (`(1.0/0.0).to_int()`): `inf`/`NaN` have no integer value.
- **Float `%` is `fmod`: the sign follows the DIVIDEND** (`-7.0 % 3.0` is `-1.0`, `7.0 % -3.0` is
  `1.0`), the rule of integer `%`, C/Rust `%` and Go `math.Mod`. Python's floored `%` follows the
  divisor (`-7.0 % 3.0` is `2.0`) and raises `ZeroDivisionError` on a zero divisor; Chezzi's is total.
- **Ordered comparisons with `NaN` are total:** `< <= > >=` against a `NaN` are `false` (never a fault),
  as in IEEE-754 / Python / Rust. `nan == nan` is `false`, `nan != nan` is `true`.
- **Inside a container an element matches by `identity or ==`** (Python's rule), so ONE `nan` value
  stored in a list is found by `==` / `in` / `index_of` / `unique` (`n := nan_expr; xs := [n]` ⇒
  `[n] == [n]`, `n in xs`), while two separately computed `NaN`s stay unequal. The bare `==` operator is
  unchanged.
- **One total order for sorting.** `sort()`, `sort_by_key`, `.min()`, `.max()` and `Comparable`'s
  `.compare()` share `f64::total_cmp` (`NaN` sorts to one end; `+0.0` and `-0.0` are EQUAL, so a stable
  sort keeps their input order, like CPython). The operators stay IEEE: `nan < 1.0` is `false` while
  `nan.compare(1.0)` is nonzero. `a.compare(a)` is `0` for a `NaN` `a`, although `a == a` is `false`.
  `compare` is callable on a scalar only through a `[T: Comparable]` bound.

**No `int`→`float` widening at any slot** (rule D3; Rust/Kotlin, not Go's untyped-constant rule). An
`int`-typed expression, literal or not, is never accepted where a `float` is expected: a typed binding,
an assignment, an argument (also through a function VALUE and to an `extern` `double` param), a
`return`, a default, a list/map element, a `Channel`/`Shared`/`Atomic` value, a `yield`, a generic
type-argument binding (`mx(1, 2.5)` with one `T`), or an `if`/`match` join
(`x := if c: 1 else: 2.5`). The error names the fix: `expected float, found int — write 1.0 (or
x.to_float())`; the mixed literal `[1, 2.5]` is `list elements differ: int vs float`. A `float` sink spelled
through a type alias (`type F = float`) obeys the same rule.
- Nothing coerces at runtime, so a `float` slot always holds a real float (`x: float = 3.0` makes
  `x / 2 == 1.5`).
- Arithmetic and comparison on VALUES still mix: `2 * 1.5` is `3.0`, and `i * f`, `x + 1` (`x: float`),
  `f += 1` and `i < f` promote by runtime tag.
- An `Any` slot keeps an `int` an `int` (`xs: List[Any] = [1, -2.5]` stores `1`), as CPython and Go's
  `var x any = 1` do.
- Lossy conversions are type errors too (`y: int = 2.3`, `-> int: return 2.3`).
- Protocol widening is a separate rule and stays (`Box[Named] = Box(A())`).

Full sink list: `syntax.md` §3.

## Type rules

- **Return inference.** Sibling `return` branches of an un-annotated fn merge with a join that does
  **not** widen `int`→`float`: `if c { return 1 } else { return 2.0 }` **conflicts** (write `2.0` in both), and
  so do `return ?1` / `return ?2.0`.
- **Carrier joins.** An `if` / `match` / `??` join of two `T!E` values keeps `T!E`: with
  `a() -> int!str` and `b() -> int!str`, `x := if c: a() else: b()` is an `int!str`, so `x?` propagates
  a `str`. No join rewrites an error type to `Error`, and two different error types (`int!str` beside
  `int!int`) do not join. A bare `!e` beside a `T!E` sibling takes that sibling's type, as a literal
  `None` beside a carrier value takes its optional (`[None, ?7]` is `List[int?]`). A carrier beside
  its plain payload (`T?` or `T!E` beside `T`) does **not** join: the error names the fix (`?x`, or
  `??x` at `T??`). See `syntax.md` "No implicit wrap" and "Join".
- **Protocol existentials cross tasks** (like Go's `chan interface`): `Channel[Error]`,
  `Channel[int!]` and `Channel[Drawable]` over any user protocol type-check. The receiver gets the
  sender's witness by handle (M3.2).
- **Map/set keys.** Any CONCRETE `Hashable` type is a valid map/set key. `Hashable` embeds `Eq`, so a
  generic `[T: Hashable]` may build, index, or mention a `Map[T, _]`/`Set[T]` and compare `T`.
- **Enum methods.** `fn name(self, …)` blocks after an enum's variants work like struct methods:
  generic-enum type params are in scope, an enum can define `str`/`add`/`compare` to satisfy
  `Stringable`/`Add`/`Comparable`, and a custom `hash` with `eq` to satisfy `Hashable`; a struct
  that lists `Hashable` with no `hash` derives one from its fields (`compare` alone is enough for
  `Comparable`, because `Eq` is free (structural `==`)), it can pass into protocol-bound generics, and it
  can overload `+`/`-`/`*`/`<`.
- **No `newtype`.** `newtype` is an ordinary identifier; a one-field `struct` with methods is the
  distinct-type idiom:

```chezzi
struct UserId {
    id: int
    fn is_admin(self) -> bool {
        return self.id < 100
    }
}

struct Meters {
    v: float
    fn add(self, other: Meters) -> Meters {
        return Meters(self.v + other.v)
    }
}
```

- **Static methods** ("no self ⇒ static"): a struct/enum method whose first parameter is not `self` is
  called `Type.method(args)`. It enables named and validating constructors (`Rect.square(5)`,
  `Email.parse(s) -> Email!str`). A protocol may require a static method, and a generic bounded by it
  calls it through the type parameter (`T.zero()`, witness passing). See `syntax.md §7a`.
- **Turbofish at the declaration site.** Explicit type args go where the generic is DECLARED: on the
  type (`Box[int].Has(5)`, `Box[int].empty()`) or on the member (`s.first[int, str](1, "x")`,
  `Box[int].make[str](x)`). `recv.name[X](args)` parses as a method turbofish on any receiver; a head
  that denotes data indexes then calls (`h.fs[k](10)`). `?.` takes the same turbofish
  (`r?.into[str]()`, `h?.fs[k](10)`). See `syntax.md §7a/§7b`.
- **Expected-type inference.** A surrounding annotation (a binding's declared type, a declared return
  type, a parameter type) pins the type parameters of a generic constructor or call that the arguments
  left free (precedence: **turbofish > arguments > annotation**), so `h: Heap[int] = Heap([], fn(x, y):
  x < y)` type-checks. A generic fn used as a VALUE is pinned the same way (`g := ident[int]`,
  `h: fn(int) -> int = ident`); an unpinned one is solved within ONE statement, else rejected at the
  read. It reaches the operand of `?`, `??` and `else` as the payload of its carrier
  (`n: int = parse("7")?` pins `T` in `-> T!`, as rustc does), and never a field receiver, an
  interpolation fragment or a range bound (`s: str = "{pick()}"` is `cannot infer type parameter
  T`). The hint does not reach a generic ctor nested inside a container literal. **Untyped constants**
  (Go's model): a literal or constant expression meets the slot it lands in, and a value outside a C
  width there is `constant 256 does not fit int8 (-128..127)`. See `syntax.md` "A GENERIC fn as a value".

## Native FFI

Chezzi is written in Rust, so the native-stdlib mechanism doubles as a foreign-function interface:
bind a Rust fn and expose it as a module member instead of reimplementing it in Chezzi.

- **`NativeFn`**: a Rust fn registered as a callable Chezzi value (a member of a native module),
  carried by `vm::Obj` (`Native`).
- **`Host` trait** (`src/native/mod.rs`): the context a native fn uses (`arg_int`/`arg_float`/
  `arg_str`, stdout/stderr/stdin, args/env/cwd), so a binding is written once and runs on the VM.
  Results flow back as a `NativeRet`, lowered to a `Value` *after* the call (GC-safe). `NativeRet`
  carries structs and maps, so a native fn can return a structured value.
- **Dependency policy:** the **core** (lexer/parser/checker/compiler/VM/GC) is Rust `std` only. The
  **runtime** links a small fixed set of crates *unconditionally* (no Cargo features): `regex`
  (`std.regex`), `ureq`+TLS (`std.request`), `libc`/`polling`/`socket2` (the netpoller + `std.net`), and
  `libffi`/`libloading` (the dynamic C-ABI FFI). See `Cargo.toml`.

**Dynamic C-ABI FFI (`extern "lib"`).** A block of statically-typed C signatures, bound at
module init by `dlopen`+`dlsym` and called at runtime through `libffi`, on the same `Host`/`NativeRet`
seam as any native fn. `extern` fns become ordinary module globals, so normal call dispatch and type
checking apply. The checker enforces **C-marshallability** on the resolved type, so a
non-marshallable param is a compile error. The user surface (marshalling types, `owned_str`, `str?`,
`ptr`, fixed-width integers, `float32`, structs by value, callbacks, varargs) is in
[`syntax.md` §12b](../syntax/15-ffi.md); the `load_*`/`store_*`/`alloc` builtins are in
`chezzi docs std.ffi`.

| Shipped | Notes |
|---|---|
| Scalars | `int` ↔ C `long`, `float` ↔ `double`, `bool` ↔ `_Bool` (1 byte; bind an int-returning predicate like `isdigit` as `-> int` and test `!= 0`), `str` → `char*` |
| Fixed-width ints | `int8`..`uint64`, imported per name from `std.ffi`; a param truncates (C cast), a return sign- or zero-extends |
| `float32` | C `float`; the program sees `float` |
| `ptr` | opaque `void*` handle, never auto-freed, cannot be forged from an int |
| `owned_str` / `str?` | return-only: copy **and** libc-`free` a `malloc`'d `char*` / `NULL` → `None` (`owned_str?` composes both) |
| Structs by value | scalar fields or nested C-marshallable structs, any depth; libffi computes the layout |
| Sync callbacks | a `fn(c-scalars-or-str) -> c-scalar` extern param becomes a libffi trampoline that C calls back synchronously; each callback `str` param is a borrowed `const char*` copied into an owned Chezzi `str` for the call (NULL or non-UTF-8 is a callback fault, zeroed result and re-raised); callback returns stay scalar/`ptr`/void (no `str` returns); a fault is caught and re-raised; trampolines are cached per closure identity/signature/thread and reused, with the closure and its captures rooted for the run |
| Same-thread stored callbacks | `ffi.pin(cb)` returns the same fn type and roots the closure; C may store the pointer and call it during a later extern call on the same OS thread; `ffi.unpin(cb)` removes the root and poisons the trampoline (invoking it afterwards aborts); pinned callbacks with no active extern call or from another thread abort. Cross-thread VM re-entry stays deferred |
| C varargs | a trailing `...`; each vararg gets C's default promotions |
| Memory access | `std.ffi` `load_*`/`store_*` and `alloc`/`alloc_zeroed`/`free`, so `qsort`/`bsearch` of a Chezzi list works |

<a id="level-3-ffi-limits"></a>
**Level-3 FFI limits (known + by design):**
- **Integer width:** bare `int` (i64) marshals as C **`long`**, 64-bit on every supported **LP64** unix
  target. Bind `int32_t` and friends with the width names. A `uint64` above `i64::MAX` wraps negative.
  There are no C-spelling aliases (`c_int`/`c_short`/…), because their width is platform-dependent.
- **Non-unix is unsupported:** on LLP64 (Windows x64) C `long` is 32-bit, so the checker **rejects
  `extern` on non-unix targets** and the `cffi` module is `#[cfg(unix)]`-gated.
- **`char*` ownership:** a plain `str` return is **borrowed** (copied, never freed), so a fresh `malloc`'d
  `char*` leaks unless you declare it `owned_str`. Only libc `free` backs `owned_str` (if `free` cannot
  be resolved, the return falls back to the leak instead of aborting). `owned_str` is your assertion that
  the buffer is `malloc`'d: declaring a static return `owned_str` corrupts the heap.
- **Non-reentrant C:** `extern` calls are **not** serialized: two OS-thread workers can be inside C at
  the same time. Calling a **non-reentrant** C function (`strtok`, `gmtime`/`localtime`, `setlocale`,
  anything with static buffers or careless `errno`) concurrently races at the C level. Use only
  thread-safe entry points.
- **Untyped, manually freed handles:** one opaque `ptr` type serves every C handle (passing the wrong
  handle is C-level UB), and the program must call the library's own destroy (`fclose(f)`); forgetting
  leaks. A `NULL` `ptr` return is `<ptr null>`, not a fault.
- **Struct fields:** a `str`/`owned_str` field (at any depth), a recursive struct and a generic struct
  are rejected at the checker. A `bool` field is a 1-byte C `_Bool`; for an int-width C boolean field
  use `int8`/`uint8`/`int32` and test `!= 0`.
- **Callback trampoline lifetime:** an unpinned callback trampoline is cached per `(closure identity,
  signature, thread)` and disarmed when its extern call returns. A stored pointer invoked when idle
  aborts with the `stored/cross-thread callbacks are not supported` message; a stored pointer invoked
  while the same closure is active in another extern call on the same thread runs against that active
  call (memory-safe caveat). Cached entries keep each closure and its captures rooted for the run.
  A same-thread stored callback must be pinned with `ffi.pin(cb)` (same fn type); `ffi.unpin(cb)`
  removes its root and poisons the trampoline (never frees it), so a later invocation aborts with
  `pinned callback invoked after ffi.unpin`. A pinned callback invoked with no active extern call on
  its thread, or from another thread, aborts with `pinned callback invoked with no active extern call
  on this thread`. Pinned trampolines run only during an extern call on the same thread.
- **Unsafe memory:** a bad pointer segfaults; double-free / use-after-free / out-of-bounds
  `store_*`/`load_*` are UB. Only the NULL base pointer is checked (a recoverable error).
- **Blocking:** a slow C call runs inline and pins its worker (an `extern` fn is not a `Kind::Blocking`
  native).

Implementation notes: an extern fn is a `vm::Obj::Cffi(Arc<Cffi>)`. The `Cffi` keeps its `Library`
alive, stores the resolved symbol as a `usize` (libloading `Symbol` is `!Send`) and rebuilds the `Cif`
per call (libffi `Cif` is `!Send`), so it is `Send + Sync`. Struct layouts and per-field offsets are
rebuilt per call through `ffi_get_struct_offsets`, so the platform ABI is libffi's. A struct return
uses a buffer of `max(struct_size, sizeof(ffi_arg))`. See `src/native/cffi.rs` and
`examples/ffi*.chz`.

**Still deferred:** `str` struct fields, cross-thread callbacks / VM re-entry (same-thread stored
callbacks ship via `ffi.pin`/`ffi.unpin`), a GC-tracked auto-freed owned-buffer type +
`realloc`, a custom user-named deallocator, and a Rust `Box<dyn Any>` "userdata" handle
for compiled-in Rust libraries. Design notes and the callback feasibility ladder:
[`ffi-and-packaging.md`](../../design/ffi-and-packaging.md).

## Type conversions & casting

Chezzi has **no `as` cast operator** and no value-level conversion protocol; the
**bound-only** `From[S]` and `TryFrom[S]` protocols exist as generic bounds, and a type converts itself
with `x.into[T]()` or an annotated `t: T = x.into()` (below). A conversion is a method on the source value, display is interpolation, and there is no implicit `int`→`float` widening at a slot
(rule D3). A conversion is therefore always visible in the source.

**A call on a scalar type's name gives its zero value.** A constructor sets fields only, and a scalar
has none, so `int()` is `0`, `float()` is `0.0`, `str()` is `""`, `bool()` is `false` and `bytes()` is
`b''` (Python `int()` is `0`, Rust `i64::default()` is `0`). A call with an argument is a type error
whose help names the form below for the argument's type.

| Form | From → To | Failure |
|------|-----------|---------|
| `n.to_float()` | `int` → `float` | never fails; past 2^53 it rounds to the nearest float (Rust `n as f64`) |
| `f.to_int()` | `float` → `int?` | truncates toward zero; `None` for NaN, ±inf and a value outside i64 |
| `s.to_int()` / `s.to_float()` | `str` → `int!` / `float!` | an error that names the cause (trims first, PEP-515 underscores): `!"to_int: cannot parse 'x' as int"`, `!"to_int: '99999999999999999999' is out of range for int"`, `!"to_float: cannot parse 'x' as float"` |
| `n.to_be_bytes(len, signed)` / `n.to_le_bytes(…)` | `int` → `bytes!` | `len` is 1 to 8; `signed` defaults to `false` (Python `to_bytes`); a negative unsigned value, a value that does not fit and a bad `len` are errors that name the cause |
| `int.from_be_bytes(b, signed)` / `int.from_le_bytes(…)` | `bytes` → `int!` | 0 to 8 bytes (`b""` is `0`); more than 8 bytes, or an unsigned 8-byte value above i64::MAX, is an error |
| `int.from(b)` / `float.from(b)` | `bool` → `int` / `float` | never fails: `true` is `1` / `1.0`, `false` is `0` / `0.0` (Rust `i64::from(true)`) |
| `int.try_from(s)` / `float.try_from(s)` | `str` → `int!` / `float!` | the parse of `s.to_int()` / `s.to_float()`, same errors (Rust `str::parse`) |
| `"{x}"` | **anything** → `str` | never fails: the `Stringable` display (`print` uses the same path, Go `fmt.Sprint`) |
| `ord(s)` / `chr(n)` | `str` ↔ codepoint `int` | narrow, single-purpose; a bad input faults |
| `s.to_ord()` / `n.to_chr()` | `str` → `int?` / `int` → `str?` | the same conversions; a bad input is `None` |

There is no `bool` conversion (Go, Rust): test the value with `x != 0` or `s.len() > 0` (`if 0`
is already a type error). A `bool` is not a number (`true + 1` is a type error); convert it with
`int.from(b)` or `float.from(b)`. There is no `float.from(int)`: an `int` past 2^53 does not
round-trip (rustc: `f64: From<i64>` is E0277); write `n.to_float()`. There is no `str.from(x)`:
write `"{x}"`. Every builtin type name heads a static call, so a missing one reads as on `int`:
`bool.zz(1)`, `int8.zz(1)` (after `import int8 from std.ffi`) and `B.zz(1)` for `type B = bool` are
*type 'bool' has no static method 'zz'* (with its own name).

| Old call | Type error help |
|----------|-----------------|
| `int(x)` on a `float` / a `str` | ``convert with `x.to_int()`, which gives int?`` / `int!` |
| `float(x)` on an `int` / a `str` | ``convert with `x.to_float()`, which gives float`` / `float!` |
| `int(x)` / `float(x)` on a `bool` | ``a bool is not a number; write `int.from(x)` `` (`float.from(x)` for `float`) |
| `str(x)` | ``render the value with `"{x}"` `` |
| `bool(x)` | ``test the value: write `x != 0` `` for a number, `` `x != None` `` for an optional, `` `x.len() > 0` `` for a type with `len` |
| `T(x)` where `x` is already a `T` | `the argument is already an int` (and so on) |
| any other argument | `List[int] does not convert to int` (and so on) |

**No implicit `int` → `float` conversion at a slot** (rule D3): write `1.0`, or `x.to_float()` for a
typed value (Rust's `let x: f64 = 1;` is E0308 too). The reverse (`float` → `int`) is a lossy type error
as well. Arithmetic and comparison on VALUES still promote by runtime tag (`2 * 1.5` is `3.0`, `i < f`).
Full rules: [Numeric semantics](03-semantics-and-conversions.md#numeric-semantics).

**Stringable:** every scalar (`int`/`float`/`bool`/`str`) intrinsically satisfies `Stringable`, so
`[T: Stringable]` generics accept them (an erased `v.str()` body dispatches to the same native
`stringify` that `"{x}"` uses). Structs/enums opt in with their own `str(self) -> str`.

**Intrinsic conformance implies a callable method.** Where a built-in satisfies a protocol
*intrinsically* (no user method), the protocol's method is callable on it: directly (`(5).str()`, `(5).add(1)`, `xs.index(0)`), inside an
erased generic body, or through a protocol-typed value (the method set is owned by
[A type's method set](../syntax/05-structs.md)), and it is defined as **exactly** the operator/primitive form:
- `a.add(b)` ≡ `a + b` (same overflow / divide-by-zero faults; `b` must have the type of
  `a`, so `(5).add(1.5)` is a type error where `5 + 1.5` is `6.5`), `a.neg()` ≡
  `-a`, and `a.compare(b)` is what `<` orders by.
- `a.eq(b)` ≡ `a == b` for a struct/enum: a struct/enum that defines `fn eq(self, other: Self) -> bool`
  OWNS its `==`. An `eq` with a GENERIC operand is an ordinary method that the operator leaves alone,
  but only on a CONCRETE receiver: **through a protocol bound, `a.eq(b)` is always the protocol's
  equality**, so `≡ a == b` holds there unconditionally (as rustc resolves `a.eq(b)` under `T: Eq` to
  `<T as PartialEq>::eq`, not to an inherent same-named method).
- `c.index(k)` ≡ `c[k]`, `c.set_index(k, v)` ≡ `c[k] = v` (returns `()`), `c.slice(r)` ≡ `c[r]`
  (`r` is a `Range`).
- `x.hash()` is exactly the hash `x` gets as a map/set key. Its numeric value is **unspecified** (a
  build-dependent 64-bit hash, possibly negative); only consistency is guaranteed: equal values hash
  equally, and it agrees with container membership.

The intrinsic grants and their methods are: `Comparable`→`compare`, `Eq`→`eq`, `Stringable`→`str`,
`Hashable`→`hash`, `Error`→`error`, `Iterable`→`iter`, `Index`→`index`, `IndexSet`→`set_index` (it embeds `Index`),
`Slice`→`slice`, `Add`/`Sub`/`Mul`/`Div`/`Mod`→`add`/`sub`/`mul`/`div`/`mod`, `Neg`→`neg`,
`BitAnd`/`BitOr`/`BitXor`/`Shl`/`Shr`→`bitand`/`bitor`/`bitxor`/`shl`/`shr`, `Contains`→`contains`.
**An operator accepts a builtin type exactly when that type satisfies the operator's protocol:**
`"a" + "b"`, `[1] + [2]`, `b"a" + b"b"` ask `Add`; `{1} - {2}` asks `Sub`; `{1} | {2}` asks `BitOr`;
`98 in b"abc"` asks `Contains`; every value satisfies `Stringable`. A type that DEFINES the method always
gets its own (intrinsic dispatch is a resolution fallback, never a shadow).

`origin()` is an `Error` **default** (a bodied method), not a requirement; only `error()` is. (As a
requirement it would un-satisfy every struct error type that has only `error()`.) A default is
callable through a protocol value when the protocol declares it. The same split covers `Eq.ne` and
`Sized.is_empty`: the mapping above lists requirements only, so a listed type inherits these unless
it writes them.

**A NATIVE-TABLE witness for a USER protocol.** A built-in (`List`/`Map`/`Set`/`str`/`bytes`/
`bytearray`) that satisfies a user-declared protocol does not use the intrinsic-grant table (a user
protocol's name cannot key a row). The witness is a REAL native method that the direct-call path
already type-checks and the VM dispatches by name (e.g. `List.len`, `List.sort`). The checker reuses
that method's signature (receiver prepended) and enforces the SAME gates as a direct call (`List.sum`
needs a numeric element; `List.sort` enforces its own `where T: Comparable`; a method with its own `[U]`
type params, like `List.map`, cannot witness at all). An erased or protocol-typed call lowers to the
same by-name dispatch as a concrete call.

`a.compare(b)` on a **NaN** operand never faults: it answers the **total order** of `sort()` /
`sort_by_key` / `.min()` / `.max()` (`f64::total_cmp`, NaN at one end), while `<`/`<=`/`>`/`>=` stay IEEE
(every NaN comparison is `false`). The method uses the total order, the operators use IEEE.
`a.compare(a)` is `0` for a NaN `a` although `a == a` is `false`, and a `±0.0` pair compares Equal by the
method and by `sort()`/`min`/`max` alike (CPython keeps `sorted([0.0, -0.0])` as `[0.0, -0.0]`).

**Exception to the equivalence:** `Iterator`'s `next` on a *raw* collection is granted but faults (a raw
collection holds no cursor position); iterate it with `for`, or call `.iter()` for a real cursor. See
[`backlog.md`](../../contributing/backlog.md).

**What does NOT exist:**

- No `as` operator (`as` in the grammar is only import aliasing).
- No value-level conversion protocol. `From[S]` and `TryFrom[S]` are **bound-only** (below):
  `c: From[int]` as an annotation is rejected, since a value cannot invoke a static ctor.
  `Into[T]` and `TryInto[T]` are bounds too: `[S: Into[float]]` / `[S: TryInto[float]]` select by
  the target, and the type lists the target it provides (`struct Rat(Into[float])`).
- `cast[T](val: Any) -> T?` (a checked downcast off `Any`) is **deferred**: it needs runtime type tags,
  because generics are erased ([`roadmap.md`](../../design/roadmap.md)).

**`From[S]`: bound-only conversion protocol.** A reserved builtin protocol. A type satisfies
`From[S]` by LISTING it in its declaration (`struct Rat(From[int], From[str])`) and writing a
**static** method `fn from(x: S) -> Self` (no `self` receiver); an instance `from(self, …)` does NOT
satisfy it.
- It is usable **only as a generic bound** `[T: From[S]]`. It is rejected as a value-annotation type
  (param/field/return/binding, also nested `List[From[int]]`/`…?`/tuple, a type alias, and a
  protocol that *embeds* a static-ctor protocol), by the static-slot rule of any static-ctor protocol.
- **`T.from(x)` through the bound** works by **witness passing**: a type parameter whose bound
  carries a static requirement, and whose body needs it, gets one hidden trailing parameter per static
  requirement of its bounds, holding the concrete type's runtime identity key and the method that
  meets the requirement there. The CALLER fills it, because the caller knows `T` and `S` (Rust picks
  the `impl From<S>` at the call the same way), so `T.from(n)` dispatches to the real type and the
  right overload while generics stay erased (nothing monomorphized; no type argument reaches the VM).
  A generic caller forwards its own witness for the same requirement. `[T: From[int] +
  From[str]]` is two witnesses, and the argument's type picks one at `T.from(x)`. The same
  mechanism serves `T.default()` on any user protocol with a static requirement.
- It does not work for: a type parameter of the enclosing TYPE, a witness-taking fn read as a function
  VALUE, and an undetermined `T`. A `spawn`/`defer` statement target is an ordinary call site. Surface:
  `syntax.md §7a`.
- Direct `Type.from(x)` needs no protocol and is the right spelling when the type is known. See
  [`roadmap.md` §3](../../design/roadmap.md).
- **`TryFrom[S]`** is the fallible twin (Rust `TryFrom`): a type witnesses it by a static
  `fn try_from(x: S) -> Self!` (or `Self!E`), called `T.try_from(x)`. A `from` returns `Self`, so a
  conversion that can fail is a `try_from`; `[T: From[str]]` never reaches a `Self!` method.
- **The builtins `int` and `float` witness both** with the statics their prelude decls declare:
  `lift[int](true)` for `fn lift[T: From[bool]](b: bool) -> T`, and `parse[int]("7")` for
  `fn parse[T: TryFrom[str]](s: str) -> T!`. A scalar's witness key is its bare name (`int`); a
  user type's key is `<module>::Name`, so a user `struct int` never collides.

**Several `from`s: overloads.** A struct or enum may declare one static `from` per source type,
as Rust's several `impl From<S>`, and one static `try_from` per source type, as several
`impl TryFrom<S>`. The declaration LISTS the protocol per source (`struct Rat(From[int],
From[str])`), and the name must be imported to write it; a caller needs no import. The argument's
type picks the overload:

```chezzi
import From from std.convert

struct Rat(From[int], From[str]) {
    n: int
    d: int
    fn from(x: int) -> Rat {
        return Rat(x, 1)
    }
    fn from(x: str) -> Rat {
        return Rat(x.len(), 3)
    }
}

a := Rat.from(3)       # the int overload: Rat(3, 1)
b := Rat.from("ab")    # the str overload: Rat(2, 3)
```

- `Type.from(x)` runs the one overload whose parameter takes `x`, with `x` checked under each
  overload's parameter as one `from` checks it (an `int?` overload takes `?3` and `None`, and
  `R.from([?1])` on `from(x: List[int?])` and `from(x: str)` runs the `List[int?]` one). There is no widening: `Rat.from(1.5)` is *type Rat has no from for float
  (it has: int, str)*. An argument that fits two overloads (`[]` against `List[int]` and `List[str]`)
  is *type annotations needed*.
- `Rat.from[S](x)` names the source instead: `Rat.from[str]("ab")` runs the `str` overload, on a
  set or on one `from`, and the argument is then checked against it. On a generic type the `[S]`
  fills the type's param: `Box.from[int](3)` on `fn from(x: T) -> Box[T]` is a `Box[int]`. `Rat.from[float](3)` is *type
  Rat has no from for float (it has: int, str)*. The `[S]` is the protocol slot, not a method type
  argument; on a plain method (no protocol keys it) a `[X]` stays *method 'make' takes no type
  argument(s)*. Read as a value, `Rat.from[int]` is that overload's fn (Rust
  `<Rat as From<i32>>::from`): `[1].map(Rat.from[int])`, `g := Rat.from[int]`, on a set or on one
  `from`; `Rat.from[float]` is *type Rat has no from for float (it has: int, str)*.
- Each overload takes one parameter named `x`, of a concrete type (not a type parameter), and declares
  its return type: `Self` for `from`, `Self!E` for `try_from`. Any other is *an overloaded from
  returns Self, found int*; a fallible `from` is *an overloaded from returns Self, found Rat!str; a
  fallible conversion is try_from*, and *an overloaded try_from returns Self!E, found Rat*.
- A type may declare both `from` and `try_from` for one source: Chezzi has no blanket impl, so the
  two never clash (Rust's `E0119` comes from its blanket `TryFrom` of a `From`).
- Two overloads may not overlap, that is, one value may not fit both. A plain `int` never wraps into
  `int?`, so `int` and `int?` no longer overlap, and neither do `Shape` and `Sq?`. `int?` and `str?`
  still overlap by `None`; `int!str` and `int!int` by a written `?3` (reported as `?int`), and so do
  `int?` and `int!str`; a protocol overlaps a concrete type that satisfies it (`Shape` and `Sq`), and
  two protocols always overlap. The error names the fitted value: *conflicting from for int:
  from(x: int) at 3:8*.
- A repeated method name overloads when the declaration LISTS a parameterized protocol that keys it
  ([protocols](../syntax/08-protocol-hooks.md#a-parameterized-protocol-keys-overloads)):
  `From[S]`'s `from` and `TryFrom[S]`'s `try_from` by the parameter, `Into[T]`'s `into` and
  `TryInto[T]`'s `try_into` by the return, a user `Parse[S]`'s `parse(x: S)` the same way. With no
  such protocol in the list (`from` overloads without `From[int]`/`From[str]`), any other repeated
  method name, an instance `from(self, …)` declared twice and a static `into(x: …)` declared twice
  are *method '…' is already defined*.
- A trace, `<fn …>` and every message call an overload `from`.
- A free `S` in `[S, T: From[S]]` is not inferred from an overloaded type: pin it.
- A bound is met by the declared signature, exactly (Rust `impl From<i32>`): `from(x: int)` meets
  `From[int]`, and `from(x: int?)` meets `From[int?]` but not `From[int]`, which is *type Rat does
  not satisfy From (method 'from' has the wrong signature)*, for one `from` or several. A direct
  call is an ordinary call: `Rat.from(?3)` on `from(x: int?)`; a plain `3` is rejected (write `?3`),
  as at every typed slot. On a set the
  bound's source picks the overload: `fn make[S, T: From[S]](x: S) ->
  T` called as `r: Rat = make("ab")` runs the `str` overload, and `make([])` on a type with `str`
  and `List[int]` overloads runs the `List[int]` one (Rust's `make(vec![])` infers `Vec<i32>` the
  same way). A source that fits two overloads (`[]` against `List[int]` and `List[str]`) is *type
  Rat does not satisfy From (type annotations needed: …)*. The declaration order never matters.
- As a value, `Rat.from` names several fns, so its position's fn type picks one, the overload
  whose fn type the position takes (as for one `from`, `fn(int?) -> R` is no `fn(int) -> R`):
  `f: fn(int) -> Rat = Rat.from` is the `int` overload (an annotated binding, a parameter, a
  return, a typed list element), and so does a generic slot's param type: `[1, 2].map(Rat.from)`
  is the `int` overload; an open return (`.map`'s `U`) takes any. With no fn type there,
  `g := Rat.from` and
  `print(Rat.from)` are *type annotations needed: Rat.from has 2 overloads (int, str)*, as
  Rust's `let g = Rat::from;` is `E0283`. A type with one `from` reads as a value as before. A
  later-param key picks by that param: `f: fn(int, str) -> M = M.build` (`Build[S]`'s
  `build(n: int, x: S)`) is the `str` overload.

**`into`: a conversion on the source.** A struct or enum converts ITSELF with an instance
`fn into(self) -> T` (Rust `impl Into<T> for Rat`), one per target type, and with
`fn try_into(self) -> T!` (Rust `impl TryInto<T>`) when the conversion can fail. The protocols
`Into[T]` and `TryInto[T]` in `std.convert` give the shape; the declaration lists each target it
provides (`struct Rat(Into[float], Into[str], TryInto[int])`). A call on an overload set names the
target:

```chezzi
import Into, TryInto from std.convert

struct Rat(Into[float], Into[str], TryInto[int]) {
    n: int
    d: int
    fn into(self) -> float {
        return self.n.to_float() / self.d.to_float()
    }
    fn into(self) -> str {
        return "{self.n}/{self.d}"
    }
    fn try_into(self) -> int! {
        if self.d != 1 {
            return !"{self.n}/{self.d} is not an int"
        }
        return ?self.n
    }
}

r := Rat(1, 2)
x := r.into[float]()       # 0.5
s := r.into[str]()         # "1/2"
n := r.try_into[int]()     # an error value: 1/2 is not an int
```

- Two or more `into`s are an overload set. The `[T]` picks the overload whose return is `T`, exactly
  (Rust's `Into<T>`). With no `[T]`, the annotation picks (Rust `let f: f64 = r.into()`):
  `f: float = r.into()`, and a carrier annotation picks a `try_into` by its payload
  (`n: int! = r.try_into()`). Under `?`, `??` or `else` the annotation names the payload of a
  carrier target: `k: int = r.into() ?? 7` picks `into(self) -> int?` (and `n: int =
  r.try_into()?` the `-> int!`); with no carrier target of that payload it picks as a plain
  annotation. `[T]` wins over the annotation, so `x: int = r.into[str]()` is the
  assignment's *cannot assign str to variable of type int*. With neither, `x := r.into()` is *into
  on Rat needs a target type: write `.into[T]()`* (no message names the receiver), and so is an
  expected type that names no target: `print(r.into())` (`print` takes `Any`), an open type var
  (`id(r.into())`); `[r].map(Rat.into)` is *type annotations needed: Rat.into has 2 overloads
  (float, str)*. A `?.` call picks the same way: `d: str? = q?.into()` and `e: float = q?.into() ??
  0.0` (`q: Rat?`); a target with
  no overload is *type Rat has no into for int (it has: float, str)*, the one error of the call.
  `Rat.into[float](r)` (or `s: str = Rat.into(r)`) is the same call through the type.
- One `into` is a plain method, as one `from`: `r.into()` calls it, `[r].map(Rat.into)` reads it, it
  satisfies a protocol that requires `fn into(self) -> float`, and it may take more params. A `[T]`
  on it is the same pick: `r.into[float]()` works when it returns `float`, and `r.into[int]()` is
  *type Rat has no into for int (it has: float)*. The receiver's type args are substituted first:
  `Box(7).into[int]()` on `struct Box[T]`'s `fn into(self) -> T` returns `int`.
- Each `into` of an overload set takes only `self` and returns a concrete type (not a type
  parameter): `T` for `into`, `T!E` for `try_into`. A `float!` `into` is *an overloaded into returns
  T, found float!; a fallible conversion is try_into*. Two `into`s with one target are *conflicting into for float: into(self) ->
  float at 3:8*. A static `fn into(x: …)` is an ordinary static method, and two of them are
  *already defined*.
- There is no blanket `into` from a `from` (Chezzi has no blanket impls): `r.into[Big]()` finds only
  a written `into`, even when `Big.from(x: Rat)` exists; call `Big.from(r)`.
- An overloaded `into` is not a method value (`r.into` is rejected, as every bound method) and does
  not witness a protocol requirement named `into`: the call site picks the target.
- In a trace, `<fn …>` and every message an overload is called `into`.

**Several owners of one conversion pair.** `B.from(x: A)`, `B.try_from(x: A)`, `A.into -> B` and
`A.try_into -> B!` may all be declared: each is its own method, called by its own spelling. Rust
forbids `impl Into<B> for A` beside `impl From<A> for B` only because its blanket `Into` of a `From`
would collide (`E0119`); Chezzi has no blanket impl.

| From `A` to `B` | Fallible | Spelled | Called |
|---|---|---|---|
| on the target `B` | no | `fn from(x: A) -> Self` | `B.from(a)`, `[T: From[A]]` |
| on the target `B` | yes | `fn try_from(x: A) -> Self!` | `B.try_from(a)`, `[T: TryFrom[A]]` |
| on the source `A` | no | `fn into(self) -> B` | `a.into[B]()` |
| on the source `A` | yes | `fn try_into(self) -> B!` | `a.try_into[B]()` |
