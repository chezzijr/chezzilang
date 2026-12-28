# Chezzi — FFI deepening & package distribution

**Status: proposal, not started** (cross-thread callbacks / VM re-entry — same-thread stored
callbacks ship via `ffi.pin`/`ffi.unpin`, §1b — the opaque-handle "userdata" value,
and the package registry). The shipped FFI surface is in
[`spec.md`](../reference/spec/01-overview-and-features.md) "Native FFI" and the `extern "lib"` chapter of the syntax
reference.

## TL;DR

- **The FFI has two seams**, both stateless (value in, value out): Level-2 compiled-in Rust natives,
  and Level-3 `extern "lib"` (dlopen + libffi).
- **Strong libraries (Burn, torch-class) are blocked, even Rust ones.** The blocker is the value
  model, not linking: no `Value` can hold a live foreign object, so a stateful `Tensor`/`Model` has
  nowhere to live.
- **The fix is one feature: an opaque-handle value ("userdata")**, typed through the existing
  `seed_stdlib_structs` nominal-type mechanism. Land it pre-JIT, because it changes the value layout.
- **A package registry splits in two.** Pure-Chezzi packages are source, no recompile. Native
  packages are the hard part: pip/wheels work for Python because C has a stable ABI, and Rust does
  not. Chezzi must first freeze a narrow `repr(C)` plugin seam.

---

## 1. Where FFI stands

| | Level-2 native seam | Level-3 dynamic C-ABI (`extern "lib"`) |
|---|---|---|
| Mechanism | Rust `fn` compiled into the `chezzi` binary, registered in `native_members` | `dlopen` + `dlsym` + `libffi` at module init |
| Lives in | `src/native/` (`Host`/`NativeRet`/`NativeFn`) | `src/native/cffi.rs` |
| Used by | `std.math`/`io`/`os`/`fs`/`time`/`regex`/`request`/`net` | user `extern "lib"` blocks |
| Crosses | `NativeRet`/`NativeArg` (primitives, list, struct, map, `T!E`, `T?`) | C scalars, fixed-width ints, `float32`, `bool` ↔ `_Bool`, `str` → `char*`, opaque `ptr`, flat-scalar structs by value, C varargs, sync callbacks (C-scalar or borrowed-`str` params, C-scalar/`ptr`/void returns) |
| State | none: `NativeFn` is a bare `fn` pointer | none |
| Recompile to add? | yes: statically linked | no: dlopen at runtime |

Both seams follow the CPython built-in-C-module model. Neither can hold a live foreign object across
calls. The checker is the one extern-type resolver: it records the resolved, width-bearing C type of
each param and return, and both backends read that table.

**Shipped slices** (design notes in the history record): sync callbacks (including borrowed-`str`
params); same-thread stored callbacks (`ffi.pin`/`ffi.unpin`); pointer-deref
`ffi.load_*`/`store_*`; the C-buffer layer `ffi.alloc`/`alloc_zeroed`/`free`; C variadics
(TICKET-217); `bool` = C `_Bool`.

## 1b. Open FFI items

### Stored and cross-thread callbacks

A callback that C keeps and calls after the extern call returns, or calls from its own thread.
Event-driven libraries need it (GLib/GTK signals, libuv, libcurl progress, SDL audio, GLFW input,
`signal`, `atexit`).

**Same-thread stored callbacks now ship via `ffi.pin` / `ffi.unpin`; cross-thread re-entry stays
deferred.** `ffi.pin[F](cb: F) -> F` returns the same function value and entries the closure in the
run-shared `PinnedCallbacks` table (`vm/root_registry.rs`), which `Vm::gc_roots` walks. `ffi.unpin`
removes the root and calls `cffi::poison_pin`, marking the pin's process-lifetime trampolines
poisoned (the pointer is leaked, never freed, because C may still hold it). A pinned trampoline
checks its poison flag, then the thread's active extern-call frame (installed as an RAII guard around
every `ffi_call`): with an active door it reads the C args, calls
`Host::invoke_pinned_callback`, and stashes the first fault into that extern call's fault slot so the
call re-raises it. There is no per-call host pointer in a pinned trampoline; it never re-enters the
VM off a door.

An UNPINNED trampoline is still cached per `(closure identity, C signature, owner thread)` and
reused, so repeated extern calls with one closure allocate one trampoline instead of leaking one per
call. The cache is keyed by a stable process-unique identity interned in the VM's run-shared
`CallbackRoots` table (never a bare `GcRef` slot), and it keeps each cached closure and its captures
rooted for the run/cache lifetime (bounded by distinct closure values). When its extern call returns,
the cached trampoline is disarmed. A later call from C prints this to stderr and calls `abort()`
(SIGABRT, shell status 134):

```
chezzi FFI: callback invoked after the extern call that received it returned; stored/cross-thread callbacks are not supported
```

An unpinned callback called from another thread during the extern call aborts with
`chezzi FFI: callback invoked from a thread other than the one that made the extern call; stored/cross-thread callbacks are not supported`.
Caveat: if C stores an unpinned pointer and invokes it while the same closure is active in another
extern call on the same thread, it runs against that active extern call (memory-safe); idle and
off-thread calls still abort. When libffi's pool cannot grow (many distinct callback
closures/signatures/threads), the call fails with the recoverable error
`cannot allocate a callback trampoline for argument N to 'f': the FFI closure pool is exhausted`.

A pinned callback aborts loudly with distinct raw-`write(2)` messages in the two unsupported cases:
after `ffi.unpin` (`chezzi FFI: pinned callback invoked after ffi.unpin; ...`) and with no active
extern call on the current thread / on a foreign thread (`chezzi FFI: pinned callback invoked with no
active extern call on this thread; ...`). Re-pinning an already-pinned callback, unpinning one that
is not pinned, and reusing one pin with a different C callback signature are recoverable errors.

**One piece is still needed:**

- **Thread-safe VM re-entry.** This is the gating decision for cross-thread callbacks (audio
  callbacks, event loops on library threads). `ctypes` relies on the GIL. The M:N engine has no GIL.
  Options: a mini-GIL (one global lock for all C → Chezzi re-entry), or thread-marshalling that moves
  the call onto the owning fiber's thread (Node N-API `threadsafe_function`, JNI
  `AttachCurrentThread`). A pinned callback invoked from a foreign thread today aborts with the
  no-active-extern-door message rather than re-entering the VM.

The callback fault rule carries forward: a faulting callback writes a zeroed return value, and the
fault is re-raised as the extern call's own error (`ctypes` prints to stderr and returns 0). A
callback `str` parameter is a borrowed `const char*` copied into an owned Chezzi `str` for the call;
a NULL pointer or non-UTF-8 bytes takes that same fault path before the callback body runs. Callback
returns stay scalar/`ptr`/void, so `str`/`owned_str` returns are rejected.

### C buffers

Open: a GC-tracked, auto-freed owned-buffer type (bounds and lifetime tracking), list ↔ buffer
copy helpers (`write_ints`/`read_ints`), and `ffi.realloc`. `bytes` ↔ buffer is `load_bytes`/`store_bytes`. Today double free, use after free and
out-of-bounds `load_*`/`store_*` are documented UB.

## 2. Why strong libraries are blocked

Linking a Rust crate is easy: add it to `Cargo.toml` and a `native_members` entry. Using it hits three
walls in the value model and the GC boundary (`src/native/mod.rs`):

1. **No opaque-handle `Value`.** A `burn::Tensor<B,D>` fits no `NativeRet` variant. Flattening to
   `List[float]` deep-copies every call and loses zero-copy. Fatal for tensors.
2. **`NativeFn` is a stateless `fn` pointer.** A model, device, autodiff graph or optimizer has
   nowhere to live.
3. **The GC boundary.** Native code never touches a `GcRef`. A foreign object held by a Chezzi value
   must be GC-tracked and `Send + Sync`: every M:N worker can reach it through the run's one heap. A Burn tensor is
   none of these by default (often `!Send` on GPU).

Python's strength is hand-written C-extension modules on the full C-API, not `ctypes`. Chezzi's
equivalent is the Level-2 seam. The route to Burn mirrors PyO3/numpy: a Rust binding crate exposed
through Level-2, once the seam can carry a handle.

## 3. The bridge: an opaque-handle value ("userdata")

1. **Value layer:** a heap object `Obj::Native(Arc<dyn Any + Send + Sync>)`. GC trace is a no-op;
   collection drops the `Arc`, and Rust `Drop` frees the foreign memory.
2. **Seam layer** (`src/native/mod.rs`): `NativeRet::Handle(Arc<dyn Any + Send + Sync>)` and
   `Host::arg_handle(i) -> Result<Arc<dyn Any+Send+Sync>, HostError>`; the native fn downcasts.
3. **Type layer:** reuse `seed_stdlib_structs` (`src/checker/mod.rs`). `Match`/`ClientResponse` are
   already synthetic structs with no AST. A `Tensor` handle seeds the same way: nominal, no fields,
   methods only. No new type-system machinery.
4. **Binding crate:** `src/native/tensor.rs`, the PyO3/numpy adapter pattern:
   ```rust
   fn matmul(h: &mut dyn Host) -> Result<NativeRet, HostError> {
       let a = h.arg_handle(0)?.downcast_ref::<Tensor<B,2>>()...;
       let b = h.arg_handle(1)?...;
       Ok(NativeRet::Handle(Arc::new(a.matmul(b))))   // handle in, handle out — never copied
   }
   ```

```chezzi
import Tensor from std.tensor
t = Tensor.from([1.0, 2.0, 3.0, 4.0], [2, 2])
print(t.matmul(t))      # data lives in the Arc handle — zero-copy, no GC churn
```

Stateful APIs (model, device, optimizer) are more handles; no extra mechanism.

**Hazards:** the `Send + Sync` bound is required by the M:N workers. A `!Send` GPU
backend must sit behind a mutex-actor or be gated. Tensor data never marshals to `List[float]`; it
stays in the handle.

## 4. Types: enrich the library, never the language

The language keeps its simple types. Libraries add **nominal opaque types** (names with methods), with
no const generics, typeclasses or dependent types. Burn's `Tensor<Backend, const Dim, Kind>` cannot
be expressed, so:

| | approach | result |
|---|---|---|
| **A. Monomorphize at the boundary** (recommended) | one opaque `Tensor`; backend fixed in the adapter; dtype and shape are runtime facts | the numpy model; a shape mismatch is a runtime error |
| B. Phantom nominal variants | `FloatTensor`/`IntTensor` as separate seeded types | a little more static safety, more boilerplate, no shape checks |

Pick A. It matches `std.json`'s `Json` (a dynamic enum validated at runtime) and every successful
dynamic-language ML binding. Shape and dtype errors depend on data. **Rule:** a library introduces
type names (opaque), never type-system features.

## 5. Bootstrapping: no plan, and FFI sits below the line

There is no self-host plan. The VM is the hot core; a VM written in Chezzi runs on a VM and kills the
perf track. The ceiling is the CPython model: front end self-hostable in theory, runtime native.

```
  Chezzi compiler front-end   ← self-hostable in theory (never hot)
─────────────────────────────  ← bootstrap line
  VM / GC / scheduler          ← native forever
  native seam + handles        ← THE FFI boundary, by definition never self-hosted
```

A Burn binding lives below the line, so binding Rust libraries and bootstrapping never collide.

## 6. Package registry: two kinds, three native models

### 6.1 Pure-Chezzi packages: do first

`.chz` source only. The registry serves source and the resolver imports it. No recompile.

**Status 2026-12-07: shipped without a registry.** Dependencies are git repositories (or local
paths), selected by a tag or a full commit and pinned in `chezzi.lock`; `chezzi add` / `fetch` /
`vendor` cover install and offline builds. A package can ship a `.so` through `[libraries]` and its
own `extern` blocks bind to it. A registry index and archive `sha256` remain future work; neither
changes the import rule or the lock's `source + rev` shape.

### 6.2 Native packages: the hard part

Today a native module means editing `src/native/` and `Cargo.toml` and recompiling the binary. You
cannot `chezzi add burn` against an installed binary.

| model | `chezzi add burn` does | cost |
|---|---|---|
| **A. Recompile-the-world** (Zig-like) | vendored Rust crate + glue; `chezzi build` links a project-specific binary | ABI-safe and simple; every native dep is a Rust rebuild; needs the Rust toolchain |
| **B. Dynamic plugins** (CPython C-ext) | prebuilt `cdylib`; `chezzi` dlopens it at module init | no user rebuild; needs a frozen `repr(C)` seam ABI |
| **C. C-ABI wrapper** (`extern "lib"`) | manifest → a system `.so` + Chezzi wrapper source | mostly built (see §1); unpinned stored callbacks abort and cross-thread callbacks abort (§1b; same-thread stored callbacks use `ffi.pin`/`ffi.unpin`) |

### 6.3 Rust has no stable ABI

The `Host`/`NativeRet`/`Arc<dyn Any>` seam is a Rust ABI (`String`, `Vec`, trait objects). A plugin
built against `chezzi 0.1` breaks on `0.2`. Model B needs a narrow, versioned `repr(C)` plugin ABI
first (an `abi_stable`-style contract). That is its own milestone.

### 6.4 Staging

```
Phase 1: pure-Chezzi packages, git upstream        ← shipped 2026-12-07 (no registry yet)
Phase 2: C-ABI packages via extern "lib"           ← shipped path; packages map `.so` via [libraries]
Phase 3a: first-party Rust bindings (Burn)         ← recompile-the-world (Model A); Burn wants
          via vendored static link                     static linking anyway
Phase 3b (optional): frozen repr(C) cdylib         ← Model B, only AFTER the value model settles
```

## 7. Python's model, and why it works there

pip is Model B: C-extension modules, prebuilt wheels (PEP 427), and ABI tags + manylinux
(`numpy-2.0-cp312-cp312-manylinux_x86_64.whl`). It works because **C has a stable ABI and Rust does
not.** CPython took ~30 years (C-API, stable ABI / PEP 384, wheels, manylinux) to get there.

Three caveats:

1. No matching wheel → pip builds from source (sdist) with a C compiler: Python also falls back to
   recompile-the-world.
2. torch wheels bundle CUDA statically: Model A inside a Model B wrapper.
3. The C-API leaks CPython internals, so PyPy emulates it (`cpyext`, slow), and numpy 2.0 broke ABI.

**Lesson:** a seam ABI that exposes VM/GC internals blocks every later value-model or JIT change. Keep
the `repr(C)` seam narrow (handles + primitives) and freeze it only after the value model settles.

```
pure-Chezzi registry        = pip for pure-Python packages
extern "lib" C wrappers      = ctypes/cffi packages
frozen repr(C) cdylib seam   = wheels + C-extensions   ← the prereq Python got from C for free
recompile-from-source        = pip sdist fallback
```

## 8. Ordering

```
8B Value (done)  →  userdata handle variant  →  freeze narrow repr(C) plugin ABI  →  (JIT)
                                               ↘ Model-A recompile path & pure-Chezzi
                                                 registry work the whole time (no ABI needed)
```

- **Userdata is pre-JIT:** it adds a `Value` kind that the JIT would otherwise hard-code. A native call
  is opaque to the JIT, so they are otherwise independent.
- **Model A and the pure-Chezzi registry need no ABI work** and can ship first.
- **Model B is last:** it is the only piece that needs a frozen value model.

## See also

- [`spec.md`](../reference/spec/01-overview-and-features.md): "Native FFI" (Level-2/3 detail, v1 limits FFI-2/3/7) and
  "Still deferred".
- [`roadmap.md` §4](roadmap.md#4-optimizations-open-levers): perf levers and the Cranelift JIT.
- `src/native/mod.rs`: the `Host`/`NativeRet`/`NativeFn` seam.
- `src/checker/mod.rs` `seed_stdlib_structs`: the nominal opaque-type mechanism.
