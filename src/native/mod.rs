//! The native FFI seam (M6c): the mechanism by which a Rust function is exposed as a callable
//! Chezzi value, so `std.math`/`std.io`/`std.os` can reach things pure Chezzi cannot (file I/O,
//! the OS, `f64` intrinsics).
//!
//! This module deliberately knows **nothing** about the VM's value representation. A native
//! binding is written once against the [`Host`] trait and runs unchanged on the bytecode VM
//! (`Copy` `Value` + GC handles). The VM
//! implements [`Host`] over its own argument stack and lowers the returned [`NativeRet`] into its
//! own value type *after* the call returns — so native code never touches a `GcRef`, and
//! the VM's "allocate only at instruction boundaries" GC invariant holds by construction.
//!
//! This is the CPython-built-in-C-module model (compiled-in bindings), **not** dynamic `cdylib`/
//! C-ABI loading — that (Level-3) stays deferred per `docs/reference/spec/`.

// Dynamic C-ABI FFI is unix-only: it builds on `dlopen`/libffi, and `int` marshals as C `long`
// (64-bit on every supported LP64 unix target; on a non-unix LLP64 target like Windows x64 C `long`
// is 32-bit, which would silently truncate). The checker rejects `extern` on non-unix (see
// `checker::hoist`), so this module + its `Op::MakeCffi`/`Obj::Cffi`/`Value::Cffi` consumers are
// only reached on unix. All supported Chezzi targets are unix; non-unix is unsupported by design.
#[cfg(unix)]
pub mod cffi;
pub mod compression;
pub mod concurrency;
pub mod crypto;
pub mod encoding;
pub mod fd;
pub mod ffi;
mod file_fd;
pub mod fs;
pub mod io;
pub mod math;
pub mod net;
pub mod os;
pub mod process;
pub mod rand;
pub mod regex;
pub mod request;
mod request_head;
pub mod signal;
pub mod std_embed;
pub mod time;
pub mod uuid;

use std::collections::{BTreeMap, HashMap};

/// The source of lines for `std.io.read_line`. Tests inject a fixed buffer for determinism; the CLI
/// uses the real process stdin (read lazily, one line at a time, so it never blocks until needed).
///
/// **Every task shares ONE stdin** (Go's `os.Stdin` / Python's `sys.stdin`), so `Clone` SHARES the
/// source, never copies the data: a line goes to exactly one reader — never duplicated, never
/// dropped. Which task gets a given line is nondeterministic; `None` means genuinely exhausted.
#[derive(Debug, Default, Clone)]
pub enum Stdin {
    /// No input — `read_line` immediately reports EOF. The host config for an embedder with no
    /// stdin (and the deterministic default for tests / `run_file`).
    #[default]
    Empty,
    /// Fixed bytes (used by tests and embedders to inject stdin). Behind a shared `Arc<Mutex<..>>`:
    /// a clone reads the SAME queue, so a line consumed by one task is gone for all — cloning the
    /// `VecDeque` by value would hand every worker its own copy of every line.
    Injected(std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<u8>>>),
    /// The real process stdin. A UNIT variant on purpose: [`REAL_STDIN`] is the process-global, locked
    /// source, and one `read_line` call takes that lock for the whole call — so concurrent readers get
    /// whole lines, never interleaved bytes. Never read `std::io::stdin()` elsewhere or wrap it in a
    /// per-worker `BufReader`: that steals bytes into a private buffer and drops lines.
    Real,
}

/// The process stdin and its one buffer. The buffer is ours, not `std::io::Stdin`'s, because only
/// ours can be asked what it holds without a read ([`Stdin::buffered_line`]). A read as large as
/// std's own buffer goes past that one, so nothing stays in it.
static REAL_STDIN: std::sync::LazyLock<std::sync::Mutex<std::io::BufReader<std::io::Stdin>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(std::io::BufReader::new(std::io::stdin())));

impl Stdin {
    /// A shared injected-lines stdin (the test/embedder source).
    pub fn lines(lines: impl IntoIterator<Item = String>) -> Stdin {
        Stdin::Injected(std::sync::Arc::new(std::sync::Mutex::new(
            lines
                .into_iter()
                .flat_map(|l| format!("{l}\n").into_bytes())
                .collect(),
        )))
    }

    /// Run one read on the source, under its lock for the WHOLE call: a line, or the bytes of one
    /// UTF-8 scalar, go to one reader. What a read leaves in the source's buffer is the next read's.
    fn read<T>(&self, op: impl FnOnce(&mut dyn std::io::BufRead) -> T) -> T {
        match self {
            Stdin::Empty => op(&mut std::io::empty()),
            Stdin::Injected(q) => op(&mut *q.lock().unwrap()),
            Stdin::Real => op(&mut *REAL_STDIN.lock().unwrap_or_else(|e| e.into_inner())),
        }
    }

    /// Read the next line (trailing `\n`/`\r\n` stripped); `None` at EOF.
    pub fn read_line(&mut self) -> Result<Option<String>, HostError> {
        let mut buf = String::new();
        let n = self.read(|r| r.read_line(&mut buf)).map_err(io_err)?;
        Ok((n > 0).then(|| strip_eol(&buf).to_string()))
    }

    /// The next line, when a whole one that is valid UTF-8 is in the buffer already and no other task
    /// reads; else `None`, and the caller asks `read_line`. Never waits.
    pub fn buffered_line(&mut self) -> Option<String> {
        fn take(r: &mut dyn std::io::BufRead, held: usize) -> Option<String> {
            // `held` > 0: the buffer answers with no read.
            let buf = (held > 0).then(|| r.fill_buf().ok()).flatten()?;
            let end = buf.iter().position(|b| *b == b'\n')? + 1;
            let line = strip_eol(std::str::from_utf8(&buf[..end]).ok()?).to_string();
            r.consume(end);
            Some(line)
        }
        match self {
            Stdin::Empty => None,
            Stdin::Injected(q) => {
                let mut q = q.try_lock().ok()?;
                let held = q.len();
                take(&mut *q, held)
            }
            Stdin::Real => {
                let mut r = REAL_STDIN.try_lock().ok()?;
                let held = r.buffer().len();
                take(&mut *r, held)
            }
        }
    }

    /// Read ALL remaining stdin to EOF as one `str` (Python's `sys.stdin.read()`); `""` at a clean
    /// EOF. Drains the shared source, so a later read in ANY task then sees EOF. Non-UTF-8 stdin is a
    /// fault ([`Stdin::read_bytes`] reads any byte).
    pub fn read_all(&mut self) -> Result<String, HostError> {
        let mut buf = String::new();
        self.read(|r| r.read_to_string(&mut buf)).map_err(|e| {
            if e.kind() == std::io::ErrorKind::InvalidData {
                not_utf8()
            } else {
                io_err(e)
            }
        })?;
        Ok(buf)
    }

    /// Read up to `n` bytes: what is there, as soon as there is any. Empty at EOF or for `n` = 0.
    pub fn read_bytes(&mut self, n: usize) -> Result<Vec<u8>, HostError> {
        if n == 0 {
            return Ok(Vec::new());
        }
        self.read(|r| {
            loop {
                match r.fill_buf() {
                    Ok(b) => {
                        let got = b[..n.min(b.len())].to_vec();
                        r.consume(got.len());
                        return Ok(got);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(io_err(e)),
                }
            }
        })
    }

    /// Read ONE Unicode scalar (a 1-char `str` — Chezzi has no `char`/`rune` scalar); `None` at a
    /// clean EOF. Reads exactly the bytes of one UTF-8 scalar. A partial (truncated at EOF) or
    /// invalid sequence is a fault, distinct from the clean `None`.
    pub fn read_char(&mut self) -> Result<Option<String>, HostError> {
        self.read(|r| {
            // Read exactly one byte, transparently retrying a signal-interrupted (EINTR) read the
            // way std's buffered `read_line`/`read_to_string` do — `read_char` MUST NOT fault
            // where its siblings silently retry (the anti-drift contract). `Ok(None)` = EOF.
            fn read_one(r: &mut dyn std::io::BufRead) -> Result<Option<u8>, HostError> {
                let mut b = [0u8; 1];
                loop {
                    match r.read(&mut b) {
                        Ok(0) => return Ok(None),
                        Ok(_) => return Ok(Some(b[0])),
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(e) => return Err(io_err(e)),
                    }
                }
            }
            let first = match read_one(r)? {
                None => return Ok(None), // clean EOF
                Some(b) => b,
            };
            // Classify the leading byte → total scalar length (1..=4); a continuation/invalid
            // byte at the START is undecodable.
            let len = match first {
                0x00..=0x7F => 1,
                0xC0..=0xDF => 2,
                0xE0..=0xEF => 3,
                0xF0..=0xF7 => 4,
                _ => return Err(not_utf8()),
            };
            let mut bytes = Vec::with_capacity(len);
            bytes.push(first);
            for _ in 1..len {
                match read_one(r)? {
                    None => return Err(not_utf8()), // truncated mid-scalar
                    Some(b) => bytes.push(b),
                }
            }
            match String::from_utf8(bytes) {
                Ok(s) => Ok(Some(s)),
                Err(_) => Err(not_utf8()),
            }
        })
    }
}

fn io_err(e: std::io::Error) -> HostError {
    HostError {
        message: e.to_string(),
    }
}

fn not_utf8() -> HostError {
    HostError {
        message: "stdin: stream is not valid UTF-8".into(),
    }
}

/// Engine-neutral runtime configuration the [`Host`] exposes to native std modules: program args
/// (`std.os.args`), environment (`std.os.env`), and stdin (`std.io.read_line`). [`Default`] is the
/// deterministic, inert config used by Rust tests and by `run_file` (empty args/env, EOF stdin); the
/// CLI builds one from the real process via [`HostConfig::from_process`]. `chezzi test` takes only the
/// real env ([`HostConfig::process_env`]).
#[derive(Debug, Default, Clone)]
pub struct HostConfig {
    pub args: Vec<String>,
    /// The process environment. SHARED (`Arc<Mutex<…>>`), not deep-cloned, when an M:N worker is
    /// spawned (`sched.rs`) — so `std.os.setenv` from inside a task is visible to the parent and
    /// siblings, matching process-global env semantics
    /// (Python `os.environ` / Go `os.Setenv` are visible across threads). The `Mutex` guards the
    /// concurrent access from real OS-thread workers.
    pub env: std::sync::Arc<std::sync::Mutex<HashMap<String, String>>>,
    /// What `std.os.setenv`/`unsetenv` changed. Shared like `env`.
    pub env_changes: EnvChanges,
    pub stdin: Stdin,
    /// STREAM the program's stdout/stderr straight to the process's real streams (one locked write
    /// per `print` → line-atomic), instead of accumulating into the VM's captured buffers. Only the
    /// `chezzi run` CLI sets this; `Default` = `false` = the BUFFERED sink, which is what every test
    /// helper and every embedder gets — and what keeps golden-test output byte-identical.
    pub stream: bool,
}

/// The variables a program changed: a new value, or `None` when it removed the variable. A child
/// process gets these ON TOP of the real environment it inherits. It is not built from
/// [`HostConfig::env`], which holds decoded text: a variable that is not UTF-8 would be damaged.
pub type EnvChanges = std::sync::Arc<std::sync::Mutex<BTreeMap<String, Option<String>>>>;

impl HostConfig {
    /// Build a config from the real process: program args (everything after the script path is the
    /// caller's responsibility to pass in), the full environment, and real stdin.
    pub fn from_process(args: Vec<String>) -> Self {
        HostConfig {
            args,
            env: Self::process_env(),
            env_changes: EnvChanges::default(),
            stdin: Stdin::Real,
            stream: false,
        }
    }

    /// The real process environment, as one shared map. `from_process` and the `chezzi test` VM
    /// (`Vm::for_program`) read it here, so `chezzi run` and `chezzi test` see the same env.
    pub fn process_env() -> std::sync::Arc<std::sync::Mutex<HashMap<String, String>>> {
        // `vars_os`, not `vars`: `std::env::vars()` PANICS on a non-UTF-8 key or value, so one
        // hostile variable anywhere in the environment aborted startup with rc=101 — even for a
        // program that never touches `std.os`. Decoding is LOSSY (invalid bytes → U+FFFD, so two
        // raw keys can collide, last wins); documented in `std.os` docs (`chezzi docs std.os`).
        // Collection ORDER is irrelevant here — `os.environ` sorts by key before lowering.
        std::sync::Arc::new(std::sync::Mutex::new(
            std::env::vars_os()
                .map(|(k, v)| {
                    (
                        k.to_string_lossy().into_owned(),
                        v.to_string_lossy().into_owned(),
                    )
                })
                .collect(),
        ))
    }
}

/// An error raised by a native function. Engine-agnostic: each engine maps it to its own
/// `RuntimeError` (attaching the call's source span).
#[derive(Debug, Clone, PartialEq)]
pub struct HostError {
    pub message: String,
}

/// Map a helper's `Result<T, String>` to a chezzi `Result` (`Err` carries the helper's message).
/// THE one `T!E` lowering for a native's own helper result — `regex` and `crypto` both call it.
pub(crate) fn result_of<T>(r: Result<T, String>, ok: impl FnOnce(T) -> NativeRet) -> NativeRet {
    match r {
        Ok(v) => NativeRet::Ok(Box::new(ok(v))),
        Err(e) => NativeRet::Err(e),
    }
}

/// A value produced by a native function, in a host-neutral form. The VM lowers this
/// into its own `Value` once the native call returns — allocating heap objects at that point.
/// `Ok`/`Err`/`Some`/`None` lower to the built-in
/// `Result` / `Option` enums the VM already registers.
#[derive(Debug, Clone, PartialEq)]
pub enum NativeRet {
    Int(i64),
    Float(f64),
    Bool(bool),
    Str(String),
    /// R1 — raw bytes. Lowers to the IMMUTABLE `bytes` value (`Obj::Bytes`, Python's
    /// `open(path,'rb').read()` model); a caller wanting mutation writes `bytearray(b)`. There is
    /// deliberately no `ByteArray` variant — one seam variant, one lowering.
    Bytes(Vec<u8>),
    List(Vec<NativeRet>),
    /// A struct instance: type name + named fields in declaration order. The checker must know a
    /// struct of this `name` with matching field types (seeded for stdlib structs like
    /// `ClientResponse`/`Match`). Each engine lowers this to its own struct value.
    Struct {
        name: String,
        fields: Vec<(String, NativeRet)>,
    },
    /// A `{k: v, …}` map, insertion-ordered. Used by e.g. `std.request` response headers
    /// (`map[str, str]`). Keys MUST be unique: lowering pushes entries verbatim (it does not dedup),
    /// so the caller is responsible for upholding the language's map unique-key invariant.
    Map(Vec<(NativeRet, NativeRet)>),
    Ok(Box<NativeRet>),
    Err(String),
    Some(Box<NativeRet>),
    None,
    Nil,
    /// An opaque C-ABI handle: a raw pointer address (`void*`), carried as a `usize` so it stays
    /// `Send` and never touches the GC. Produced by an `extern "lib"` fn declared `-> ptr`
    /// (`src/native/cffi.rs`) and by `std.ffi.null()`. A NULL return lowers to `Ptr(0)` — it does
    /// **not** fault (unlike a `str` return), since NULL is a legitimate "creation failed" signal for
    /// handle APIs. Each engine lowers this to its own opaque pointer value (`Obj::Ptr`/`Value::Ptr`).
    /// Untyped (no `FILE*` vs `sqlite3*` distinction) and never auto-freed — the author calls the
    /// library's own destroy (e.g. `fclose`); see `docs/reference/spec/` §Level-3 FFI limits.
    Ptr(usize),
    /// An open fd ([`fd::FdCore`]). Each lowering allocates one handle over the core.
    Fd(std::sync::Arc<fd::FdCore>),
    /// Lowers to a tuple.
    Tuple(Vec<NativeRet>),
    /// Only from a [`Kind::Fd`] native, for its first argument ([`fd::FdCore::poll`]): the fd has
    /// nothing to read. The engine waits until it has (at most `limit_ms`, counted from the first
    /// wait of the call, then the call is `!"timeout"`; `<= 0` does not wait) and calls the native
    /// again with the same arguments.
    Park {
        limit_ms: Option<i64>,
    },
}

/// The field names of native struct `name`, in decl order, as its `native struct` in `std/*.chz`
/// declares them ([`std_embed::NATIVE_STRUCT_LAYOUTS`]). `None` for a name with no fielded decl.
pub fn native_struct_layout(name: &str) -> Option<&'static [&'static str]> {
    std_embed::NATIVE_STRUCT_LAYOUTS
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, fields)| *fields)
}

/// D5 — an offloaded blocking native's already-extracted argument, in `Send` primitive form (no heap
/// `GcRef`). The engine materializes these on the worker (heap live) before handing a blocking call
/// to the dirty pool; the off-heap host serves them back to the native fn off-thread. The scoped
/// blocking fns take int / str / bytes args; float / bool are carried for completeness.
#[derive(Debug, Clone, PartialEq)]
pub enum NativeArg {
    Int(i64),
    Float(f64),
    Bool(bool),
    Str(String),
    /// R1 — raw bytes (a `bytes` arg, copied out at the boundary), pre-extracted so
    /// a BLOCKING native taking binary data (`std.io.write_bytes`) can still offload to the dirty
    /// pool. Without this variant extraction returns `None` and the call quietly runs INLINE on a
    /// core worker (right answer, pinned worker — the D5 invariant it exists to protect), so it is
    /// unprovable black-box: it is pinned by direct unit tests on `Vm::extract_native_args` +
    /// `OffloadHost::arg_bytes`.
    Bytes(Vec<u8>),
    /// An insertion-ordered `map[str, str]`, pre-extracted so a blocking native that reads a map arg
    /// (today only `std.request.request`'s custom headers) can still offload to the dirty pool: the
    /// off-heap host has no `Vm`/heap, so the map is snapshotted into owned `(String, String)` pairs
    /// before the handoff and served back via [`Host::arg_str_map`]. Order is preserved (the engine
    /// reads the map in insertion order), so header order is deterministic.
    Map(Vec<(String, String)>),
    /// An ordered `list[str]`, pre-extracted so a blocking native that reads a list-of-strings arg
    /// (today only `std.process.run_args`'s argv) can still offload to the dirty pool: the off-heap
    /// host has no `Vm`/heap, so the list is snapshotted into owned `String`s before the handoff and
    /// served back via [`Host::arg_str_list`]. Order is preserved (it IS the argv), so the spawned
    /// process sees the same argument vector.
    List(Vec<String>),
    /// The absent value of a `T?` argument (`request.get`'s `timeout_ms = None`).
    None,
    /// A present `T?` argument: its payload.
    Some(Box<NativeArg>),
}

/// The engine-agnostic context a native function operates through. Object-safe (`&mut dyn Host`):
/// arguments are read by index (already evaluated and bounds-checked by the engine before the
/// call), and side-effects (stdout/stderr, stdin, process/env) route through the host so they hit
/// the engine's captured output buffer and injected configuration — never real stdio/process state
/// directly (keeps runs deterministic and testable).
pub trait Host {
    fn arg_count(&self) -> usize;
    /// `args[i]` as an int; errors if it is not an int.
    fn arg_int(&mut self, i: usize) -> Result<i64, HostError>;
    /// Whether `args[i]` is an int (no promotion). Lets a numeric-polymorphic native fn
    /// (`abs`/`min`/`max`) pick an int vs float result without consuming the argument.
    fn arg_is_int(&self, i: usize) -> bool;
    /// `args[i]` as a float; an int argument is promoted (matches the builtin `sqrt`).
    fn arg_float(&mut self, i: usize) -> Result<f64, HostError>;
    /// `args[i]` as a bool; errors if it is not a bool. Used by the C-ABI FFI (`extern`) to marshal a
    /// Chezzi `bool` into a C `int`. The default returns a "no bool args" error so a host that never
    /// passes bools (the std-module test fixtures / off-heap host) needn't implement it.
    fn arg_bool(&mut self, i: usize) -> Result<bool, HostError> {
        let _ = i;
        Err(HostError {
            message: "this host does not support bool arguments".into(),
        })
    }
    /// `args[i]` as an opaque C-ABI pointer handle (a raw address). Used by the C-ABI FFI (`extern`)
    /// to marshal a Chezzi `ptr` into a C `void*`, and by `std.ffi.is_null`. The default returns a
    /// "no ptr args" error so a host that never passes handles (the std-module test fixtures /
    /// off-heap host) needn't implement it.
    fn arg_ptr(&mut self, i: usize) -> Result<usize, HostError> {
        let _ = i;
        Err(HostError {
            message: "this host does not support pointer arguments".into(),
        })
    }
    /// `args[i]` as a C-marshallable value shape, for the C-ABI FFI (`extern`): a scalar
    /// (`Int`/`Float`/`Bool`/`Str`/`Ptr`) as itself, and a struct as a [`NativeRet::List`] of its fields
    /// in declaration order, recursively (a nested struct field is itself a `List`). The cffi layer
    /// writes it at the libffi offsets (`write_field`); struct params and C varargs both read through
    /// it. The default errors, so a host that never passes these (the std-module test fixtures /
    /// off-heap host) needn't implement it.
    fn arg_c_value(&mut self, i: usize) -> Result<NativeRet, HostError> {
        let _ = i;
        Err(HostError {
            message: "this host does not support C struct or vararg arguments".into(),
        })
    }
    /// Synchronously RE-ENTER the engine to invoke the closure passed as extern arg `arg_index`,
    /// with `args` the C scalars the C library handed back to the callback trampoline. The engine
    /// fetches its own closure value at that arg index (the cffi layer never sees an engine `Value`),
    /// runs it, and lowers the result back to an engine-neutral [`NativeRet`]. This is the one seam
    /// that lets a `fn(...)`-typed extern param work at all (the cffi layer builds a libffi
    /// trampoline whose userdata holds `*mut dyn Host` + `arg_index`; when C calls it the trampoline
    /// routes here). Sync, same-thread, scalar-only (callbacks #4): the closure fires inside the
    /// extern call on the calling thread (no GC rooting, no cross-thread hand-off). The default errors
    /// so a host that never passes callbacks (the std-module / off-heap fixtures) needn't implement it.
    fn invoke_callback(
        &mut self,
        arg_index: usize,
        args: &[NativeRet],
    ) -> Result<NativeRet, HostError> {
        let _ = (arg_index, args);
        Err(HostError {
            message: "this host does not support callbacks".into(),
        })
    }
    /// A STABLE, process-unique identity for the callback value passed as extern arg `i` (the VM
    /// interns each `Func`/`Closure` argument in its run-shared rooted callback table and returns
    /// that token). The cffi trampoline cache keys on `(identity, signature, owner thread)` so
    /// repeated calls with one closure reuse one trampoline while distinct closure values (e.g. same
    /// body, different captures) never share one. The default returns `None`: the cffi layer then
    /// treats every call as a fresh identity (no cross-call reuse), so a host that never passes
    /// callbacks need not implement this.
    fn callback_identity(&self, i: usize) -> Option<u64> {
        let _ = i;
        None
    }
    /// The run-shared pin id for the callback value passed as extern arg `i` when that value was
    /// pinned with `ffi.pin` (`None` for an ordinary unpinned callback). A pinned callback gets a
    /// process-lifetime trampoline that C may store and invoke during a later extern call on the
    /// same thread. Default `None`: hosts that never pass callbacks need not implement it.
    fn pinned_callback_id(&self, i: usize) -> Option<u64> {
        let _ = i;
        None
    }
    /// Synchronously RE-ENTER the engine to invoke the closure rooted by the run-shared pin
    /// `pin_id`, with the C scalars the C library handed a pinned callback trampoline. Same seam
    /// as [`Host::invoke_callback`], except the pin table roots the closure (no per-call arg pins
    /// are needed) and the trampoline has no per-call host pointer. The default errors, so a host
    /// that never pins callbacks (the std-module / off-heap fixtures) needn't implement it.
    fn invoke_pinned_callback(
        &mut self,
        pin_id: u64,
        args: &[NativeRet],
    ) -> Result<NativeRet, HostError> {
        let _ = (pin_id, args);
        Err(HostError {
            message: "this host does not support pinned callbacks".into(),
        })
    }
    /// `args[i]` as an owned string; errors if it is not a str.
    fn arg_str(&mut self, i: usize) -> Result<String, HostError>;
    /// `args[i]` as an insertion-ordered `map[str, str]`, returned as owned `(key, value)` pairs in
    /// map insertion order. Errors if the arg is not a map or any key/value is not a str. Used by
    /// `std.request.request` to read custom request headers.
    fn arg_str_map(&mut self, i: usize) -> Result<Vec<(String, String)>, HostError>;
    /// `args[i]` as an ordered `list[str]`, returned as owned `String`s in list order. Errors if the
    /// arg is not a list or any element is not a str. Used by `std.process.run_args` to read the argv
    /// it spawns without a shell. The default returns a "no list args" error so a host that never
    /// passes lists (the std-module test fixtures, the FFI callback host) needn't implement it.
    fn arg_str_list(&mut self, i: usize) -> Result<Vec<String>, HostError> {
        let _ = i;
        Err(HostError {
            message: "this host does not support list arguments".into(),
        })
    }
    /// R1 — `args[i]` as raw bytes, copied out at the boundary (no heap aliasing). A `bytes` only:
    /// every seam param is typed `bytes`, and a `bytearray` is NOT assignable to a `bytes` sink
    /// (commit 7b29552 — a mutable buffer aliased as immutable `bytes` is the hole that rule closes);
    /// a caller converts with `bytes(ba)`, exactly as in CPython. Anything else is an arg-type error.
    /// The default returns a "no bytes args" error so a host that never passes binary data (the
    /// std-module test fixtures, the FFI callback host) needn't implement it.
    fn arg_bytes(&mut self, i: usize) -> Result<Vec<u8>, HostError> {
        let _ = i;
        Err(HostError {
            message: "this host does not support bytes arguments".into(),
        })
    }
    /// Let `f` read the `bytes` of `args[i]`. The default reads a copy; a host that can reach the heap
    /// lends the bytes themselves, so a search in a large block costs no copy per call.
    fn with_bytes(&mut self, i: usize, f: &mut dyn FnMut(&[u8])) -> Result<(), HostError> {
        f(&self.arg_bytes(i)?);
        Ok(())
    }
    /// `args[i]` as an open fd (`std._fd`). DEFAULTED to an error: only a native that runs on the
    /// worker takes one.
    fn arg_fd(&mut self, i: usize) -> Result<std::sync::Arc<fd::FdCore>, HostError> {
        let _ = i;
        Err(HostError {
            message: "this host does not support fd arguments".into(),
        })
    }
    /// Wake what is parked on the netpoller under `key`, whose fd closes: its call runs again and
    /// finds the fd closed. Only a native that takes an fd calls it.
    fn end_parks(&mut self, _key: usize) {
        unreachable!("this host runs no fd native")
    }
    /// Make the fresh channel `args[i]` a timer that is ready from `deadline` on. DEFAULTED to an
    /// error, as [`Host::arg_fd`].
    fn fire_channel_at(&mut self, i: usize, deadline: std::time::Instant) -> Result<(), HostError> {
        let _ = (i, deadline);
        Err(HostError {
            message: "this host does not support channel arguments".into(),
        })
    }
    /// Append to the program's captured stdout buffer.
    fn write_stdout(&mut self, s: &str);
    /// Append to the program's captured stderr buffer.
    fn write_stderr(&mut self, s: &str);
    /// [`Host::write_stdout`] of raw bytes. Only a native that takes an fd calls it, so a host that
    /// runs none has no body for it: a silent default would lose the program's output.
    fn write_stdout_bytes(&mut self, _b: &[u8]) {
        unreachable!("this host runs no fd native")
    }
    /// [`Host::write_stderr`] of raw bytes, with the same default.
    fn write_stderr_bytes(&mut self, _b: &[u8]) {
        unreachable!("this host runs no fd native")
    }
    /// Read one line from the injected stdin source; `None` at EOF. The trailing newline is
    /// stripped.
    fn read_line(&mut self) -> Result<Option<String>, HostError>;
    /// Read ALL remaining stdin to EOF as one `str`; `""` at a clean EOF. DEFAULTED to EOF-equivalent
    /// (`""`) so a stdin-less test/embedder host needs no override; the real `VmHost` delegates to its
    /// shared `Stdin` source (same seam as `read_line`, so it inherits shared-stdin behavior).
    fn read_all(&mut self) -> Result<String, HostError> {
        Ok(String::new())
    }
    /// Read ONE Unicode scalar as a 1-char `str`; `None` at a clean EOF, a fault on a partial/invalid
    /// UTF-8 sequence. DEFAULTED to EOF (`None`) — same override story as `read_all`.
    fn read_char(&mut self) -> Result<Option<String>, HostError> {
        Ok(None)
    }
    /// Read up to `n` raw bytes; empty at EOF. DEFAULTED to EOF — same override story as `read_all`.
    fn read_bytes(&mut self, n: usize) -> Result<Vec<u8>, HostError> {
        let _ = n;
        Ok(Vec::new())
    }
    /// The next stdin line if it can be had with no wait ([`Stdin::buffered_line`]).
    fn buffered_line(&mut self) -> Option<String> {
        None
    }
    /// Flush this host's stdout. DEFAULTED to a no-op, and that default is what every host in-tree
    /// uses: the captured/buffered sink has nothing to flush, and the streaming CLI's stdout is
    /// UNBUFFERED (its writer thread `flush`es every message — see `vm::stream`), so there is nothing
    /// left in a buffer to push. It stays on the trait as the seam a buffering embedder would want,
    /// and as what `io.flush()` calls. It must NEVER wait on stdout's consumer: a fiber blocked on a
    /// stalled reader pins a core worker (the D5 invariant).
    fn flush_stdout(&mut self) {}
    /// Wait until everything the program printed has reached the real stdout and stderr, so that a
    /// child which inherits them writes after it. It waits on stdout's consumer, so only a
    /// [`Kind::Blocking`] native may call it. DEFAULTED to a no-op: a buffered sink has no real stream.
    fn drain_output(&mut self) {}

    /// The program arguments (injected; defaults to empty).
    fn os_args(&self) -> Vec<String>;
    /// An environment variable from the injected environment.
    fn os_env(&self, key: &str) -> Option<String>;
    /// The current working directory, as RAW OS bytes (W7-8). NOT a `String`: the cwd can be any byte
    /// sequence the OS allows, and decoding it here (`display().to_string()`, lossy) was the last
    /// member of the W7-8 lossy-path family — `os.getcwd()` handed back a `str` naming nothing.
    fn os_getcwd(&self) -> Result<Vec<u8>, HostError>;
    /// ALL environment variables (from the same injected env `os_env` reads), sorted by key so the
    /// map is deterministic (the backing store is a `HashMap` with per-instance
    /// random iteration order). DEFAULTED to empty so only the real `VmHost` overrides — test/off-heap
    /// hosts inherit the inert default.
    fn os_environ(&self) -> Vec<(String, String)> {
        vec![]
    }
    /// Set an environment variable in the injected env (the SAME map `os_env`/`os_environ` read), so a
    /// `std.os.setenv` is observed by both. DEFAULTED to a no-op (test/off-heap hosts).
    fn os_setenv(&mut self, _key: String, _value: String) {}
    /// Remove an environment variable from the injected env (the same map `os_env`/`os_environ` read).
    /// DEFAULTED to a no-op (test/off-heap hosts).
    fn os_unsetenv(&mut self, _key: String) {}
    /// The variables `os_setenv`/`os_unsetenv` changed, for a child process. DEFAULTED to none.
    fn os_env_changes(&self) -> Vec<(String, Option<String>)> {
        vec![]
    }

    /// Record a cooperative-exit request (`std.os.exit(code)`). The engine stores the code and the
    /// native fn returns an error sentinel that unwinds past any `recover` to the top level, where
    /// the driver reports the code as the process exit status. The status is the LOW 8 BITS of the
    /// code (`code & 0xff`), like POSIX `exit(3)`/bash/Python/Go: `-1` → 255, `300` → 44, `0` → 0.
    /// Default: no-op (test hosts).
    fn request_exit(&mut self, _code: i64) {}
}

/// A Rust function callable from Chezzi. A bare `fn` pointer (no captured state, no generics) so it
/// can live behind an `Rc`/`GcRef` cheaply and compare/clone trivially.
pub type NativeFn = fn(&mut dyn Host) -> Result<NativeRet, HostError>;

/// **How the engine must RUN a native** — the one behavioural property of a native fn, carried on its
/// registry entry ([`native_members`]) rather than matched by name at the dispatch site.
///
/// This is `future.md` §3c: these properties used to live in string matches far from the entry — a
/// 40-name `is_blocking` list plus three `"sleep_ms"` arms in `vm/call.rs` plus a
/// `name == "connect" || name == "listen"` check — so **a new blocking native that forgot to join the
/// list failed SILENTLY**: nothing errored, no test went red, it just pinned an M:N core worker for
/// the syscall's duration (the D5 starvation the classification exists to prevent). As a field of
/// every `MEMBERS` tuple, omitting it is a **compile error** instead.
///
/// It rides the entry → `vm::heap::Obj::Native` (bound in `vm/exec.rs`) → `Vm::invoke_native`, so
/// the dispatch site never compares a name: no lookup, and no bare-name ambiguity (`std.io::_append`
/// and `std.fs::_append` are distinct entries with different kinds — under the old name-keyed scheme
/// they collided and were kept apart only by check ORDER plus an exemption list in a test).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Run inline on the calling worker: pure CPU (math/crypto/encoding/regex/ffi) or a call that
    /// touches the host stdio/os state (`print`, `now`) and so *cannot* run off-heap.
    Inline,
    /// D5 — a blocking, **off-heap-safe** syscall the M:N engine offloads to the dirty/blocking pool
    /// instead of running inline, so it can't pin a core worker (the G3 starvation). "Off-heap-safe"
    /// is the contract that lets it run on a pool thread with no `Vm`: it reads only primitive args
    /// (`arg_int`/`arg_str`/`NativeArg::{Map,List,Bytes}`) and returns a primitive [`NativeRet`] — it
    /// never touches the heap, the stdout/stderr buffers, stdin, or os state during the blocking part
    /// (so [`Host`]'s I/O methods are `unreachable!` on the off-heap host). The set: `std.io`'s four
    /// file-seam members, all of `std.fs`, `std.request` (network) and `std.process` (subprocess).
    /// Also a cancellation checkpoint (see `vm/call.rs`).
    Blocking,
    /// A wait whose **deadline we own** (`std.time.sleep_ms`): it rides the timer thread (park +
    /// deadline-wake) rather than a pool thread, and is a CONTINUOUS cancellation + `--timeout`
    /// checkpoint for its whole duration (W7-16/17/18) — not merely at entry like a `read(2)` in the
    /// kernel, which is not ours to cut short. Blocking in every other respect (offload gate, entry
    /// cancel checkpoint).
    TimedWait,
    /// A syscall on an open file (`std._fd`). Its first argument says whether it can wait without end:
    /// the `Fd` ([`fd::FdCore::waits`]) or, for `open`, the path ([`fd::path_waits`]). On a FIFO or a
    /// device it waits as [`Kind::HostWait`] does; on a file on disk it runs on the worker, detached
    /// from the GC.
    Fd,
    /// D6 — `std.net.connect`/`listen`, named by its [`NetOp`]. It allocates a `Socket`/`Listener`
    /// handle over an `Arc`'d core, which a pure off-heap native cannot, so the engine runs it itself
    /// (`Vm::net_connect_or_listen`), and the registered `net::intercepted` placeholder never executes.
    InterceptNet(NetOp),
    /// S2 — `std.process._spawn`, named by its [`ProcessOp`]. Same reason as [`Kind::InterceptNet`]
    /// (allocates a `Child` handle over an `Arc`'d core); run by `Vm::process_spawn`, and the
    /// registered `process::intercepted` placeholder never executes.
    InterceptProcess(ProcessOp),
    /// TICKET-151 (W14-40) — an inline native that WAITS ON THE HOST for an unbounded time (`std.io`'s
    /// stdin readers). It touches host stdio, so it cannot be offloaded (the off-heap host's
    /// `read_line` is `unreachable!`); instead the engine demotes the worker around the call and
    /// gives its width slot back, so a runnable sibling is not starved (`Vm::invoke_native`).
    HostWait,
    /// `std.ffi.pin`/`unpin`, named by its [`FfiOp`]. The engine runs them (`Vm::ffi_pin_native`)
    /// because they add/remove a rooted closure in the run-shared pin table; the registered
    /// `ffi::intercepted` placeholder never executes.
    InterceptFfi(FfiOp),
}

impl Kind {
    /// Does this native block its worker long enough to need the D5 treatment — the M:N offload gate
    /// and the entry cancellation checkpoint? True for [`Kind::Blocking`] and [`Kind::TimedWait`]
    /// (the two arms of the old `is_blocking` name list); false for everything the engine runs inline
    /// or intercepts.
    ///
    /// EXHAUSTIVE on purpose (no `_` arm): a future `Kind` must be classified here deliberately, or it
    /// does not compile. A catch-all would silently default a new variant to "does not block" — the
    /// same silent-omission failure this enum exists to abolish, one level up.
    pub fn blocks(self) -> bool {
        match self {
            Kind::Blocking | Kind::TimedWait => true,
            Kind::Inline
            | Kind::HostWait
            | Kind::Fd
            | Kind::InterceptNet(_)
            | Kind::InterceptProcess(_)
            | Kind::InterceptFfi(_) => false,
        }
    }

    /// Does the engine run this native ON the worker thread while it waits on the host, so the
    /// worker's runner slot (and width permit) must be given back for the call? True for
    /// [`Kind::Blocking`] (run in place inside a callback, where the offload is unavailable),
    /// [`Kind::HostWait`] and [`Kind::Fd`] (when its fd can wait); false for the rest. Not
    /// [`Kind::blocks`]: that drives the offload gate,
    /// which a `HostWait` native must never reach.
    ///
    /// EXHAUSTIVE on purpose (no `_` arm), for the same reason as [`Kind::blocks`].
    pub fn holds_host_thread(self) -> bool {
        match self {
            Kind::Blocking | Kind::HostWait | Kind::Fd => true,
            Kind::Inline
            | Kind::TimedWait
            | Kind::InterceptNet(_)
            | Kind::InterceptProcess(_)
            | Kind::InterceptFfi(_) => false,
        }
    }
}

/// The `std.net` or `std._signal` call a [`Kind::InterceptNet`] member is: the engine's `Vm::net_connect_or_listen`
/// matches it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetOp {
    /// `connect(addr)`: a connected `Socket`.
    Connect,
    /// `listen(addr, reuseaddr)`: a bound `Listener`.
    Listen,
    /// `_connect_unix(path)`: a connected Unix-domain `Socket`.
    ConnectUnix,
    /// `_listen_unix(path)`: a bound Unix-domain `Listener`.
    ListenUnix,
    /// `std._signal.open(names)`: a `Socket` that gets one byte per signal.
    Signals,
}

/// The `std.process` call a [`Kind::InterceptProcess`] member is: the engine's `Vm::process_spawn`
/// matches it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessOp {
    /// `_spawn(command, args, env, cwd)`: a running `Child` with piped stdin/stdout/stderr.
    Spawn,
}

/// The `std.ffi` call a [`Kind::InterceptFfi`] member is: the engine's `Vm::ffi_pin_native` owns
/// the run-shared pin table and roots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FfiOp {
    /// `pin(cb)`: root the callback closure and return it unchanged.
    Pin,
    /// `unpin(cb)`: unroot the callback and poison its pinned trampolines.
    Unpin,
}

impl HostError {
    /// A missing positional argument (the engine's bounds check failed for index `i`).
    pub fn missing_arg(i: usize) -> Self {
        HostError {
            message: format!("missing argument {i}"),
        }
    }
    /// A wrong-typed argument at index `i`.
    pub fn arg_type(i: usize, want: &str, got: &str) -> Self {
        HostError {
            message: format!("argument {i} must be {want}, got {got}"),
        }
    }
}

/// Strip a line terminator the way Go `bufio.ScanLines` does: ONE trailing `\n`, then ONE `\r`
/// (`dropCR`). `"a\r\r\r\n"` -> `"a\r\r"`, and a final unterminated `"b\r\r"` -> `"b\r"`. Shared by
/// `io.read_line` and `io.input` (`Stdin::read_line`, `Stdin::buffered_line`); `trim_end_matches` ate EVERY `\r` (W14-7).
pub fn strip_eol(line: &str) -> &str {
    let l = line.strip_suffix('\n').unwrap_or(line);
    l.strip_suffix('\r').unwrap_or(l)
}

/// Helper for native functions: assert an exact argument count, else a uniform error.
pub fn expect_args(h: &dyn Host, name: &str, n: usize) -> Result<(), HostError> {
    let got = h.arg_count();
    if got == n {
        Ok(())
    } else {
        Err(HostError {
            message: format!("{name}() expects {n} argument(s), got {got}"),
        })
    }
}

/// One callable member of a native module: `(name, fn, kind)`.
pub type Member = (&'static str, NativeFn, Kind);

/// Every native std module, `(import name, callable members)`: the one list of native modules.
/// Each one's signature is its `std/<M>.chz` (bodyless `native fn`/`native struct` decls, harvested
/// by the checker); its members are `(name, fn, kind)`, the single source of truth for how each one
/// is called and, since `future.md` §3c, how it is run ([`Kind`]). `std.concurrency` has no callable
/// members left (the Executor/Task natives moved to `std/concurrency/executor.chz`); its four TYPE
/// names lower via the compiler's name→opcode path. `std.string` is absent: it is a plain Chezzi
/// file.
pub const MODULES: &[(&str, &[Member])] = &[
    ("std.math", math::MEMBERS),
    ("std.io", io::MEMBERS),
    ("std.os", os::MEMBERS),
    ("std.process", process::MEMBERS),
    ("std.rand", rand::MEMBERS),
    ("std.fs", fs::MEMBERS),
    ("std.time", time::MEMBERS),
    ("std.regex", regex::MEMBERS),
    ("std.request", request::MEMBERS),
    ("std.net", net::MEMBERS),
    ("std.ffi", ffi::MEMBERS),
    ("std.encoding", encoding::MEMBERS),
    ("std.crypto", crypto::MEMBERS),
    ("std.compression", compression::MEMBERS),
    ("std.uuid", uuid::MEMBERS),
    ("std._signal", signal::MEMBERS),
    ("std._fd", fd::MEMBERS),
    ("std.concurrency", concurrency::MEMBERS),
];

/// If this dotted import path names a native std module ([`MODULES`]), return its canonical
/// `'static` name. Only a two-part `std.<m>` path is one: `import std.concurrency.collection` loads
/// `std/concurrency/collection.chz` as a plain file.
pub fn native_name(path: &[String]) -> Option<&'static str> {
    match path {
        [a, b] if a == "std" => MODULES
            .iter()
            .map(|(name, _)| *name)
            .find(|name| name.strip_prefix("std.") == Some(b.as_str())),
        _ => None,
    }
}

/// The callable members of native module `module` ([`MODULES`]), as `(name, fn, kind)`. Empty for
/// an unknown name.
pub fn native_members(module: &str) -> &'static [Member] {
    MODULES
        .iter()
        .find(|(name, _)| *name == module)
        .map(|(_, members)| *members)
        .unwrap_or(&[])
}

/// TICKET-179: the ONE table of native methods that mutate their receiver in place. The checker's
/// `mutates_receiver` (`src/checker/mod.rs`) reads this function for the DEC-089 warning. A new mutating native goes here and nowhere else:
/// `checker::tests::receiver_write_table_matches_observed_behavior` runs every native method and
/// fails until this table agrees with the observed receiver change.
pub fn is_mutating_native_kind(kind: &str, method: &str) -> bool {
    match kind {
        "List" => matches!(
            method,
            "push"
                | "pop"
                | "reverse"
                | "sort"
                | "sort_by"
                | "sort_by_key"
                | "extend"
                | "insert"
                | "remove"
                | "set"
                | "try_remove"
        ),
        "Map" => matches!(method, "insert" | "remove" | "update"),
        "Set" => matches!(method, "insert" | "remove"),
        "bytearray" => matches!(method, "push" | "pop" | "extend" | "reverse" | "set"),
        _ => false,
    }
}

/// The ONE table of native methods whose plain answer (no `T?` or `T!`) is the only sign that nothing
/// was done: a discarded one warns. It gives the builtin types that have such a `method`. `Set.insert`
/// is not here: the value is in the set either way.
pub fn must_use_native_kinds(method: &str) -> &'static [&'static str] {
    if method == "set" {
        &["List", "bytearray"]
    } else {
        &[]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    /// Every module in [`MODULES`] is a native module path that injects something: callable members,
    /// or (only `std.concurrency` today) the `native struct` type decls its table no longer carries.
    #[test]
    fn native_modules_all_have_members() {
        let mut type_decls: Vec<String> = Vec::new();
        for (i, (rel, _)) in std_embed::STD_FILES.iter().enumerate() {
            let (module, _) = std_embed::decode_ast(i).expect("std file parses");
            if module
                .stmts
                .iter()
                .any(|s| matches!(s.kind, crate::ast::StmtKind::NativeStruct { .. }))
            {
                let path = format!("std.{}", rel.trim_end_matches(".chz").replace('/', "."));
                type_decls.push(path);
            }
        }
        for (module, members) in MODULES {
            let path: Vec<String> = module.split('.').map(str::to_string).collect();
            assert_eq!(native_name(&path), Some(*module), "not a native module");
            assert!(
                !members.is_empty() || type_decls.iter().any(|m| m == module),
                "{module} has no callable members and no native type"
            );
        }
    }

    /// F7 — every native struct's layout is its `native struct` decl in `std/*.chz`, and every
    /// builder of one names exactly that decl's fields (the VM places them by name). `FileInfo`'s builder reads a
    /// real file, so `fs::tests::fs_stat_reads_metadata` checks it against the same layout.
    #[test]
    fn native_layout_is_the_std_decl() {
        let mut decls: Vec<(String, Vec<String>)> = Vec::new();
        for i in 0..std_embed::STD_FILES.len() {
            let (module, _) = std_embed::decode_ast(i).expect("std file parses");
            for stmt in &module.stmts {
                if let crate::ast::StmtKind::NativeStruct { name, fields, .. } = &stmt.kind
                    && !fields.is_empty()
                {
                    decls.push((
                        name.clone(),
                        fields.iter().map(|f| f.name.clone()).collect(),
                    ));
                }
            }
        }
        let table: Vec<(String, Vec<String>)> = std_embed::NATIVE_STRUCT_LAYOUTS
            .iter()
            .map(|(n, fs)| (n.to_string(), fs.iter().map(|f| f.to_string()).collect()))
            .collect();
        assert_eq!(table, decls, "the generated layouts are not the std decls");
        let status = std::process::Command::new("true")
            .output()
            .expect("run `true`");
        let built = [
            regex::match_to_ret(regex::MatchData {
                text: "a".into(),
                start: 0,
                end: 1,
                groups: vec![],
            }),
            request::response_ret(200, Vec::new(), vec![]),
            process::proc_result_ret(status),
        ];
        let mut covered = vec!["FileInfo".to_string()];
        for ret in built {
            let ret = match ret {
                NativeRet::Ok(inner) => *inner,
                other => other,
            };
            let NativeRet::Struct { name, fields } = ret else {
                panic!("a builder returned {ret:?}");
            };
            let mut names: Vec<String> = fields.into_iter().map(|(f, _)| f).collect();
            names.sort();
            let mut decl = decls
                .iter()
                .find(|(n, _)| *n == name)
                .expect("a decl")
                .1
                .clone();
            decl.sort();
            assert_eq!(names, decl, "{name}'s builder fields are not its decl's");
            covered.push(name);
        }
        covered.sort();
        let mut all: Vec<String> = decls.into_iter().map(|(n, _)| n).collect();
        all.sort();
        assert_eq!(covered, all, "a native struct has no builder check here");
    }

    /// A standalone `Host` for unit-testing native fns in isolation from either engine.
    #[derive(Default)]
    struct MockHost {
        ints: Vec<i64>,
        stdout: String,
        stdin: VecDeque<String>,
    }

    impl Host for MockHost {
        fn arg_count(&self) -> usize {
            self.ints.len()
        }
        fn arg_int(&mut self, i: usize) -> Result<i64, HostError> {
            self.ints.get(i).copied().ok_or(HostError {
                message: "missing arg".into(),
            })
        }
        fn arg_float(&mut self, i: usize) -> Result<f64, HostError> {
            Ok(self.arg_int(i)? as f64)
        }
        fn arg_is_int(&self, i: usize) -> bool {
            i < self.ints.len()
        }
        fn arg_str(&mut self, _i: usize) -> Result<String, HostError> {
            Err(HostError {
                message: "no str args".into(),
            })
        }
        fn arg_str_map(&mut self, _i: usize) -> Result<Vec<(String, String)>, HostError> {
            Err(HostError {
                message: "no map args".into(),
            })
        }
        fn write_stdout(&mut self, s: &str) {
            self.stdout.push_str(s);
        }
        fn write_stderr(&mut self, _s: &str) {}
        fn read_line(&mut self) -> Result<Option<String>, HostError> {
            Ok(self.stdin.pop_front())
        }
        fn os_args(&self) -> Vec<String> {
            vec![]
        }
        fn os_env(&self, _key: &str) -> Option<String> {
            None
        }
        fn os_getcwd(&self) -> Result<Vec<u8>, HostError> {
            Ok(b"/".to_vec())
        }
    }

    /// A sample native fn exercising the seam: read two int args, return their sum.
    fn add(h: &mut dyn Host) -> Result<NativeRet, HostError> {
        expect_args(h, "add", 2)?;
        Ok(NativeRet::Int(h.arg_int(0)? + h.arg_int(1)?))
    }

    #[test]
    fn native_fn_reads_args_and_returns_through_host() {
        let mut host = MockHost {
            ints: vec![40, 2],
            ..Default::default()
        };
        let f: NativeFn = add;
        assert_eq!(f(&mut host), Ok(NativeRet::Int(42)));
    }

    #[test]
    fn expect_args_reports_arity() {
        let mut host = MockHost {
            ints: vec![1],
            ..Default::default()
        };
        let f: NativeFn = add;
        assert_eq!(
            f(&mut host),
            Err(HostError {
                message: "add() expects 2 argument(s), got 1".into()
            })
        );
    }

    /// `std.rand` is a native (virtual, no-file) module: it resolves to a canonical name and exposes
    /// its four scalar members. (Their kinds are asserted by
    /// `every_pure_and_host_state_module_member_is_inline` — draws are inline CPU, not I/O.)
    #[test]
    fn native_rand_module_is_wired() {
        assert_eq!(
            native_name(&["std".into(), "rand".into()]),
            Some("std.rand")
        );
        assert_eq!(native_members("std.rand").len(), 4);
        let names: Vec<&str> = native_members("std.rand")
            .iter()
            .map(|(n, _, _)| *n)
            .collect();
        assert_eq!(names, ["seed", "float", "int", "bool"]);
    }

    /// `std.encoding` / `std.crypto` / `std.uuid` are native (virtual) modules: each resolves to a
    /// canonical name and exposes exactly these members. (Their kinds — all inline, since they are pure
    /// CPU str transforms / RNG draws — are asserted by
    /// `every_pure_and_host_state_module_member_is_inline`.)
    #[test]
    fn native_encoding_crypto_uuid_wired() {
        assert_eq!(
            native_name(&["std".into(), "encoding".into()]),
            Some("std.encoding")
        );
        assert_eq!(
            native_name(&["std".into(), "crypto".into()]),
            Some("std.crypto")
        );
        assert_eq!(
            native_name(&["std".into(), "uuid".into()]),
            Some("std.uuid")
        );

        let enc: Vec<&str> = native_members("std.encoding")
            .iter()
            .map(|(n, _, _)| *n)
            .collect();
        assert_eq!(
            enc,
            [
                "base64_encode",
                "base64_encode_url",
                "base64_decode",
                "base64_decode_url",
                "base64_encode_bytes",
                "base64_decode_bytes",
                "hex_encode",
                "hex_decode",
                "url_encode",
                "url_decode",
                "query_encode",
                "query_decode",
                "url_parse",
            ]
        );
        let cry: Vec<&str> = native_members("std.crypto")
            .iter()
            .map(|(n, _, _)| *n)
            .collect();
        assert_eq!(
            cry,
            [
                "sha256",
                "sha256_bytes",
                "sha1",
                "sha1_bytes",
                "sha512",
                "sha512_bytes",
                "md5",
                "hmac_sha256",
                "secure_bytes",
                "token_hex",
                "ct_eq",
                "pbkdf2_sha256",
                "argon2id",
                "argon2id_verify",
                "aead_seal",
                "aead_open"
            ]
        );
        let uid: Vec<&str> = native_members("std.uuid")
            .iter()
            .map(|(n, _, _)| *n)
            .collect();
        assert_eq!(uid, ["v4", "uuid_seed"]);
    }

    /// `std.compression` is a native (virtual) module: one-shot gzip/zlib/raw DEFLATE, all inline.
    #[test]
    fn native_compression_module_is_wired() {
        assert_eq!(
            native_name(&["std".into(), "compression".into()]),
            Some("std.compression")
        );
        let comp: Vec<&str> = native_members("std.compression")
            .iter()
            .map(|(n, _, _)| *n)
            .collect();
        assert_eq!(
            comp,
            ["gzip", "gunzip", "zlib", "unzlib", "deflate", "inflate"]
        );
    }

    #[test]
    fn native_name_recognizes_the_three_native_modules() {
        assert_eq!(
            native_name(&["std".into(), "math".into()]),
            Some("std.math")
        );
        assert_eq!(native_name(&["std".into(), "io".into()]), Some("std.io"));
        assert_eq!(native_name(&["std".into(), "os".into()]), Some("std.os"));
        // str is a real Chezzi file, not virtual.
        assert_eq!(native_name(&["std".into(), "string".into()]), None);
        // user modules are never native.
        assert_eq!(native_name(&["foo".into(), "math".into()]), None);
        assert_eq!(native_name(&["std".into()]), None);
        // `std.concurrency` is a file-less native (type-licensing-only) module at the len-2 path...
        assert_eq!(
            native_name(&["std".into(), "concurrency".into()]),
            Some("std.concurrency")
        );
        // ...and it has no callable members left: the Executor/Task natives moved to
        // `std/concurrency/executor.chz` as plain Chezzi.
        assert_eq!(kinds("std.concurrency"), []);
        // The len-3 `std.concurrency.collection` is the REAL file — NOT native (no collision).
        assert_eq!(
            native_name(&["std".into(), "concurrency".into(), "collection".into()]),
            None
        );
    }

    /// Every member of a module, as `(name, kind)` — the shape the kind assertions below compare.
    fn kinds(module: &str) -> Vec<(&'static str, Kind)> {
        native_members(module)
            .iter()
            .map(|(n, _, k)| (*n, *k))
            .collect()
    }

    /// [`Kind::blocks`] — the predicate the D5 offload gate and the entry cancellation checkpoint use —
    /// is true for exactly the two waiting kinds. It replaced the old `is_blocking` name list, whose
    /// membership was the thing a new native could silently forget.
    #[test]
    fn only_the_waiting_kinds_block() {
        assert!(Kind::Blocking.blocks());
        assert!(Kind::TimedWait.blocks());
        assert!(!Kind::Inline.blocks());
        assert!(!Kind::Fd.blocks());
        assert!(!Kind::InterceptNet(NetOp::Connect).blocks());
        // TICKET-151: a stdin read waits on the host but must NOT reach the offload gate.
        assert!(!Kind::HostWait.blocks());
        assert!(!Kind::InterceptFfi(FfiOp::Pin).blocks());
    }

    /// TICKET-151: the kinds the engine runs on the worker thread while they wait on the host
    /// are the ones that give the worker's slot back around the call.
    #[test]
    fn holds_host_thread_is_true_for_the_kinds_run_in_place() {
        assert!(Kind::Blocking.holds_host_thread());
        assert!(Kind::HostWait.holds_host_thread());
        assert!(Kind::Fd.holds_host_thread());
        assert!(!Kind::Inline.holds_host_thread());
        assert!(!Kind::TimedWait.holds_host_thread());
        assert!(!Kind::InterceptNet(NetOp::Connect).holds_host_thread());
        assert!(!Kind::InterceptFfi(FfiOp::Unpin).holds_host_thread());
    }

    /// D5 — every member of `std.fs` (filesystem syscalls), `std.request` (HTTP via `ureq`) and
    /// `std.process` (subprocess) is off-heap-safe blocking work: primitive args, primitive returns
    /// (`Struct`/`Ok(Str)`/`Err`), no heap/stdio touch during the blocking call. All must carry
    /// [`Kind::Blocking`] so the M:N engine routes them through the dirty pool instead of pinning a core
    /// worker. Iterating MEMBERS (not a hand-copied name list) is the point: a future verb added without
    /// a kind fails to COMPILE, and one added with the WRONG kind fails here. W7-19 — EXCEPTION-FREE
    /// since 2026-08-05: `fs._stat`/`fs._walk` were carved out here while they still ran inline.
    #[test]
    fn every_syscall_module_member_is_blocking() {
        for module in ["std.fs", "std.request", "std.process"] {
            for (name, kind) in kinds(module) {
                // S2 — `_spawn` allocates a handle, so the engine runs it (`InterceptProcess`).
                if module == "std.process" && name == "_spawn" {
                    assert!(
                        matches!(kind, Kind::InterceptProcess(_)),
                        "_spawn must be intercepted"
                    );
                    continue;
                }
                assert_eq!(kind, Kind::Blocking, "{module}.{name} must be blocking");
            }
        }
    }

    /// `std.process` exposes `cmd` + the `_` byte seams behind the public wrappers (`_run`,
    /// `_run_args`, `_call`, `_spawn`) + the W6-4 bytes twins (`run_bytes`/`run_args_bytes`).
    #[test]
    fn native_process_members_and_blocking() {
        let names: Vec<&str> = native_members("std.process")
            .iter()
            .map(|(n, _, _)| *n)
            .collect();
        assert_eq!(
            names,
            vec![
                "cmd",
                "_run",
                "_run_args",
                "_call",
                "run_bytes",
                "run_args_bytes",
                "_spawn"
            ]
        );
    }

    /// `NativeArg::List` carries an ordered `list[str]` across the off-heap offload boundary so
    /// `run_args`'s argv survives the handoff to the dirty pool. The off-heap host serves it back.
    #[test]
    fn native_arg_list_variant_carries_str_vec() {
        let a = NativeArg::List(vec!["a".into(), "b".into()]);
        let b = NativeArg::List(vec!["a".into(), "b".into()]);
        assert_eq!(a, b);
        assert_ne!(a, NativeArg::List(vec![]));
    }

    /// `NativeArg::Map` carries an insertion-ordered str/str map across the off-heap offload boundary
    /// so `request()`'s headers survive the handoff to the dirty pool.
    #[test]
    fn native_arg_map_constructs_and_compares() {
        let a = NativeArg::Map(vec![("a".into(), "b".into())]);
        let b = NativeArg::Map(vec![("a".into(), "b".into())]);
        assert_eq!(a, b);
        assert_ne!(a, NativeArg::Map(vec![]));
    }

    /// Fast / pure / host-I/O natives must NOT be offloaded: pure CPU transforms (math, crypto,
    /// compression, encoding, regex, ffi, the RNG draws) are cheap, and most `std.os` members touch
    /// process state the off-heap host cannot serve. Mislabeling one as blocking would bounce it
    /// through the pool for nothing — or, for a host-state member, reach an `unreachable!` on the
    /// off-heap host. The two unbounded-syscall `std.os` members (`_which`, `username`) are the
    /// named exception below.
    #[test]
    fn every_pure_and_host_state_module_member_is_inline() {
        for module in [
            "std.math",
            "std.crypto",
            "std.compression",
            "std.encoding",
            "std.uuid",
            "std.rand",
            "std.regex",
            "std.os",
            "std.ffi",
            "std._signal",
        ] {
            for (name, kind) in kinds(module) {
                // S3 — two `std.os` members make an UNBOUNDED syscall: `_which` runs one `metadata`
                // per PATH entry, and `username` goes through NSS. They are `Kind::Blocking` like
                // every `std.fs` syscall; neither reads host state (the PATH is now an argument), so
                // the off-heap host serves them.
                if module == "std.os" && (name == "_which" || name == "username") {
                    assert_eq!(kind, Kind::Blocking, "std.os.{name} must be blocking");
                    continue;
                }
                // `ffi.pin`/`unpin` mutate the run-shared pin table and root a closure, so the VM
                // runs them itself (`Kind::InterceptFfi`) instead of a plain inline native.
                if module == "std.ffi" && matches!(kind, Kind::InterceptFfi(_)) {
                    assert!(
                        matches!(name, "pin" | "unpin"),
                        "std.ffi.{name} is the only InterceptFfi member"
                    );
                    continue;
                }
                // `open` allocates a `Socket`, so the engine runs it.
                if module == "std._signal" && name == "open" {
                    assert_eq!(kind, Kind::InterceptNet(NetOp::Signals));
                    continue;
                }
                assert_eq!(kind, Kind::Inline, "{module}.{name} must run inline");
            }
        }
    }

    /// `std.time` — `sleep_ms` is the one native whose deadline the ENGINE owns, so it is a
    /// [`Kind::TimedWait`]: it rides the timer thread and stays a cancellation + `--timeout` checkpoint
    /// for its whole duration (W7-16/17/18). The clock reads beside it are plain inline calls.
    #[test]
    fn std_time_sleep_is_the_only_timed_wait() {
        assert_eq!(
            kinds("std.time"),
            vec![
                ("now", Kind::Inline),
                ("now_ms", Kind::Inline),
                ("monotonic", Kind::Inline),
                ("sleep_ms", Kind::TimedWait),
                ("format", Kind::Inline),
                ("_fire_at", Kind::Inline),
            ]
        );
        // …and no OTHER module smuggles one in: the engine's timed-wait paths (offload timer, callback
        // demote, block-in-place) all key on this kind alone.
        for (module, _) in MODULES {
            for (name, kind) in kinds(module) {
                assert!(
                    kind != Kind::TimedWait || (*module == "std.time" && name == "sleep_ms"),
                    "{module}.{name} is a TimedWait — only std.time.sleep_ms may be"
                );
            }
        }
    }

    /// `std.io` splits two ways: the four file seams are dirty-pool [`Kind::Blocking`]; the rest touch
    /// host stdio and run inline. The syscalls of `std._fd` are [`Kind::Fd`]; a question about an fd
    /// makes none. `std.net`'s handle-allocating members are [`Kind::InterceptNet`].
    #[test]
    fn io_and_net_members_carry_their_intercept_and_blocking_kinds() {
        assert_eq!(
            kinds("std.io"),
            vec![
                ("print", Kind::Inline),
                ("eprint", Kind::Inline),
                ("read_line", Kind::HostWait),
                ("read_all", Kind::HostWait),
                ("read_char", Kind::HostWait),
                ("_read_stdin", Kind::HostWait),
                ("_buffered_line", Kind::Inline),
                ("_index_byte", Kind::Inline),
                ("_last_index_byte", Kind::Inline),
                ("flush", Kind::Inline),
                ("isatty", Kind::Inline),
                ("isatty_stdin", Kind::Inline),
                ("isatty_stderr", Kind::Inline),
                ("input", Kind::HostWait),
                ("_read_file", Kind::Blocking),
                ("_write_file", Kind::Blocking),
                // R1 — the binary whole-file twins (`write_bytes` offloads via `NativeArg::Bytes`).
                ("_read_bytes", Kind::Blocking),
                ("_write_bytes", Kind::Blocking),
            ]
        );
        assert_eq!(
            kinds("std._fd"),
            vec![
                ("open", Kind::Fd),
                ("console", Kind::Inline),
                ("read", Kind::Fd),
                ("write", Kind::Fd),
                ("seek", Kind::Fd),
                ("close", Kind::Fd),
                ("is_open", Kind::Inline),
                ("waits", Kind::Inline),
                ("has_position", Kind::Inline),
                ("udp_bind", Kind::Blocking),
                ("recv_from", Kind::Fd),
                ("send_to", Kind::Fd),
                ("local_addr", Kind::Inline),
                ("resolve", Kind::Blocking),
            ]
        );
        assert_eq!(
            kinds("std.net"),
            vec![
                ("connect", Kind::InterceptNet(NetOp::Connect)),
                ("listen", Kind::InterceptNet(NetOp::Listen)),
                ("_connect_unix", Kind::InterceptNet(NetOp::ConnectUnix)),
                ("_listen_unix", Kind::InterceptNet(NetOp::ListenUnix)),
                ("resolve", Kind::Blocking),
            ]
        );
        // The intercept kinds are exclusive to their modules: `invoke_native` hands an InterceptNet
        // to `net_connect_or_listen`, which runs its op. An fd is the first argument of a Kind::Fd.
        for (module, _) in MODULES {
            for (name, kind) in kinds(module) {
                match kind {
                    Kind::Fd => assert_eq!(*module, "std._fd", "{module}.{name}"),
                    Kind::InterceptNet(NetOp::Signals) => {
                        assert_eq!(*module, "std._signal", "{module}.{name}")
                    }
                    Kind::InterceptNet(_) => assert_eq!(*module, "std.net", "{module}.{name}"),
                    Kind::InterceptFfi(_) => assert_eq!(*module, "std.ffi", "{module}.{name}"),
                    _ => {}
                }
            }
        }
    }
}
