// vm::child — S2 `std.process.Child`: the engine-intercepted `_spawn` and the handle dispatch.
// `super::*` == the `vm` module. Mirrors vm::fileio's Reader: the handle is an `Arc`'d core outside
// the heap, and every pipe syscall waits through the `HostFd` row (a pipe can wait without end),
// so a slow child never pins a core worker. `spawn` itself rides the `Offload` row (a fork/exec is
// a blocking syscall), like `net.connect`'s name lookup.

use super::core::ChildCore;
use super::*;
use crate::base::builtin_method::ChildMethod;
use std::io::{Read, Write};
use std::process::Stdio;
use std::sync::Mutex;

/// The most bytes one `read_stdout`/`read_stderr` call allocates and returns. `n` licenses "up to
/// n", so a bigger request is answered with this many rather than a hostile allocation.
const MAX_CHILD_READ: usize = 64 * 1024 * 1024;

impl Vm {
    /// S2 — `std.process._spawn(command, args, env, cwd)`: allocate the `Child` handle. Intercepted in
    /// `invoke_native` because it allocates a heap object over an `Arc`'d core (a pure off-heap
    /// native cannot). A spawn failure is the ordinary `!e`, never a fault.
    pub(super) fn process_spawn(
        &mut self,
        op: crate::native::ProcessOp,
        args: Vec<Value>,
        span: Span,
    ) -> Result<Value, RuntimeError> {
        use crate::native::ProcessOp;
        match op {
            ProcessOp::Spawn => {}
        }
        let arg = |vm: &Vm, i: usize| -> Result<crate::vm::host::ArgCopy, RuntimeError> {
            args.get(i)
                .map(|&v| vm.copy_arg(v))
                .ok_or_else(|| vm.err(format!("spawn_child expects argument {i}"), span))
        };
        let command = arg(self, 0)?
            .str(0)
            .map_err(|e| self.err(e.message, span))?;
        let argv = arg(self, 1)?
            .str_list(1)
            .map_err(|e| self.err(e.message, span))?;
        let env = arg(self, 2)?
            .str_map(2)
            .map_err(|e| self.err(e.message, span))?;
        let env = (!env.is_empty()).then_some(env);
        let cwd = arg(self, 3)?
            .bytes(3)
            .map_err(|e| self.err(e.message, span))?;
        let cwd = (!cwd.is_empty()).then_some(cwd);
        let mut cmd = std::process::Command::new(&command);
        cmd.args(&argv)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        crate::native::process::apply_child_opts(&mut cmd, env.as_deref(), cwd.as_deref());
        // A fork/exec is a blocking syscall: run it in the door so a worker can take over.
        let spawned = self.wait_once(
            Some(WaitSpec::Offload),
            "a child spawn",
            span,
            &[],
            move |_| cmd.spawn(),
        )?;
        let mut child = match spawned {
            Ok(child) => child,
            Err(e) => return Ok(self.sock_err(format!("failed to run command: {e}"))),
        };
        let pid = child.id() as i64;
        let core = std::sync::Arc::new(ChildCore {
            inner: Mutex::new(core::ChildInner {
                stdin: child.stdin.take(),
                stdout: child.stdout.take(),
                stderr: child.stderr.take(),
                child,
            }),
            key: core::next_poll_key(),
            pid,
        });
        let handle = Value::obj(self.heap.alloc(Obj::Child(core)));
        Ok(self.sock_ok(handle))
    }

    /// Clone out the shared [`ChildCore`] behind a `Child` handle (refcount bump), mirroring
    /// [`Vm::reader_core`]. Held only for the calling method, so locking the core does not borrow
    /// the heap.
    pub(super) fn child_core(&self, h: GcRef) -> Arc<ChildCore> {
        match self.heap.get(h) {
            Obj::Child(core) => Arc::clone(core),
            Obj::Str(_)
            | Obj::Bytes(_)
            | Obj::ByteArray(_)
            | Obj::BigInt(_)
            | Obj::FloatBox(_)
            | Obj::Iter { .. }
            | Obj::List(_)
            | Obj::Tuple(_)
            | Obj::Map(_)
            | Obj::Set(_)
            | Obj::Struct { .. }
            | Obj::Enum { .. }
            | Obj::Cell(_)
            | Obj::Func { .. }
            | Obj::Closure { .. }
            | Obj::Module(_)
            | Obj::Native { .. }
            | Obj::Builtin(_)
            | Obj::Cffi(_)
            | Obj::Ptr(_)
            | Obj::Channel(_)
            | Obj::Shared(_)
            | Obj::RwShared(_)
            | Obj::Atomic(_)
            | Obj::AtomicInt(_)
            | Obj::Socket(_)
            | Obj::Listener(_)
            | Obj::Writer(_)
            | Obj::Reader(_)
            | Obj::Generator(_) => unreachable!("child_core on non-child"),
        }
    }

    /// S2 — `Child` method dispatch. Every arm touches only the `Arc`'d core, so each waits in the
    /// GC door through the `HostFd` row (a pipe or a reaping wait can block without end).
    /// `wait_child` does NOT drain the streams: the caller reads them (or uses one-shot `run`).
    pub(super) fn child_method(
        &mut self,
        h: GcRef,
        which: ChildMethod,
        args: &[Value],
        span: Span,
    ) -> Result<Value, RuntimeError> {
        match which {
            ChildMethod::Pid => {
                self.arity_err("pid", args, 0, span)?;
                let core = self.child_core(h);
                Ok(Value::int(core.pid))
            }
            ChildMethod::WriteStdin => {
                self.arity_err("write_stdin", args, 1, span)?;
                let data = self.child_bytes_arg(args, 0, "write_stdin", span)?;
                let len = data.len() as i64;
                let core = self.child_core(h);
                let outcome = self.wait_once(
                    Some(WaitSpec::HostFd),
                    "a child pipe write",
                    span,
                    &[],
                    move |_| {
                        let mut inner = core.inner.lock().unwrap_or_else(|e| e.into_inner());
                        let Some(pipe) = inner.stdin.as_mut() else {
                            return Err("write_stdin on a closed child stdin".to_string());
                        };
                        pipe.write_all(&data)
                            .and_then(|_| pipe.flush())
                            .map_err(|e| e.to_string())
                    },
                )?;
                match outcome {
                    Ok(()) => Ok(self.sock_ok(Value::int(len))),
                    Err(e) => Ok(self.sock_err(format!("write_stdin: {e}"))),
                }
            }
            ChildMethod::CloseStdin => {
                self.arity_err("close_stdin", args, 0, span)?;
                let core = self.child_core(h);
                self.wait_once(
                    Some(WaitSpec::HostFd),
                    "a child pipe close",
                    span,
                    &[],
                    |_| {
                        let mut inner = core.inner.lock().unwrap_or_else(|e| e.into_inner());
                        inner.stdin.take();
                    },
                )?;
                Ok(self.sock_ok(Value::nil()))
            }
            ChildMethod::ReadStdout => self.child_read(h, args, span, true),
            ChildMethod::ReadStderr => self.child_read(h, args, span, false),
            ChildMethod::WaitChild => {
                if args.len() > 1 {
                    return Err(self.err(
                        format!(
                            "wait_child() expects at most 1 argument, got {}",
                            args.len()
                        ),
                        span,
                    ));
                }
                let timeout = match args.first() {
                    Some(v) if self.is_integral(*v) => {
                        let ms = self.int_of(*v);
                        (ms > 0).then_some(ms)
                    }
                    Some(_) => {
                        return Err(self.err("wait_child expects an int timeout_ms".into(), span));
                    }
                    None => None,
                };
                let core = self.child_core(h);
                let outcome = self.wait_once(
                    Some(WaitSpec::HostFd),
                    "a child wait",
                    span,
                    &[],
                    move |_| {
                        let mut inner = core.inner.lock().unwrap_or_else(|e| e.into_inner());
                        crate::native::process::wait_child(&mut inner.child, timeout)
                    },
                )?;
                match outcome {
                    Ok(Some(status)) => {
                        let ret = crate::native::process::proc_result_parts(
                            Vec::new(),
                            Vec::new(),
                            status,
                        );
                        let v = self.lower_native(ret).map_err(|m| self.err(m, span))?;
                        // `proc_result_parts` is already `Ok(ProcResult)`: lower it directly (a
                        // second `sock_ok` would wrap the Result twice).
                        Ok(v)
                    }
                    Ok(None) => Ok(self.sock_err("timeout")),
                    Err(e) => Ok(self.sock_err(format!("wait_child: {e}"))),
                }
            }
            ChildMethod::Kill => {
                self.arity_err("kill", args, 0, span)?;
                let core = self.child_core(h);
                let outcome =
                    self.wait_once(Some(WaitSpec::HostFd), "a child kill", span, &[], |_| {
                        let mut inner = core.inner.lock().unwrap_or_else(|e| e.into_inner());
                        match inner.child.try_wait() {
                            Ok(Some(_)) => Ok(()), // already exited (and possibly reaped)
                            Ok(None) => inner.child.kill().map_err(|e| e.to_string()),
                            Err(e) => Err(e.to_string()),
                        }
                    })?;
                match outcome {
                    Ok(()) => Ok(self.sock_ok(Value::nil())),
                    Err(e) => Ok(self.sock_err(format!("kill: {e}"))),
                }
            }
        }
    }

    /// `Child.read_stdout(n)` / `read_stderr(n)`: up to `n` bytes (empty at EOF). One `read(2)`, not
    /// a read-until-`n`: a live child that wrote less must return rather than block for more.
    fn child_read(
        &mut self,
        h: GcRef,
        args: &[Value],
        span: Span,
        stdout: bool,
    ) -> Result<Value, RuntimeError> {
        let name = if stdout { "read_stdout" } else { "read_stderr" };
        self.arity_err(name, args, 1, span)?;
        let n = match args.first() {
            Some(v) if self.is_integral(*v) => self.int_of(*v).max(0) as u64,
            _ => return Err(self.err(format!("{name} expects an int byte count"), span)),
        };
        let take = n.min(MAX_CHILD_READ as u64) as usize;
        if take == 0 {
            let empty = Value::obj(self.heap.alloc(Obj::Bytes(Vec::new().into_boxed_slice())));
            return Ok(self.sock_ok(empty));
        }
        let core = self.child_core(h);
        let outcome = self.wait_once(
            Some(WaitSpec::HostFd),
            "a child pipe read",
            span,
            &[],
            move |_| {
                let mut inner = core.inner.lock().unwrap_or_else(|e| e.into_inner());
                let pipe: &mut dyn Read = if stdout {
                    match inner.stdout.as_mut() {
                        Some(p) => p,
                        None => return Ok(Vec::new()),
                    }
                } else {
                    match inner.stderr.as_mut() {
                        Some(p) => p,
                        None => return Ok(Vec::new()),
                    }
                };
                let mut buf = vec![0u8; take];
                loop {
                    match pipe.read(&mut buf) {
                        Ok(got) => {
                            buf.truncate(got);
                            return Ok(buf);
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(e) => return Err(e.to_string()),
                    }
                }
            },
        )?;
        match outcome {
            Ok(buf) => {
                let bytes = Value::obj(self.heap.alloc(Obj::Bytes(buf.into_boxed_slice())));
                Ok(self.sock_ok(bytes))
            }
            Err(e) => Ok(self.sock_err(format!("{name}: {e}"))),
        }
    }

    /// `args[i]` as a `bytes`, erroring with the method's name.
    fn child_bytes_arg(
        &self,
        args: &[Value],
        i: usize,
        name: &str,
        span: Span,
    ) -> Result<Vec<u8>, RuntimeError> {
        match args
            .get(i)
            .and_then(|v| v.as_obj())
            .map(|h| self.heap.get(h))
        {
            Some(Obj::Bytes(b)) => Ok(b.to_vec()),
            _ => Err(self.err(format!("{name} expects a bytes argument"), span)),
        }
    }
}
