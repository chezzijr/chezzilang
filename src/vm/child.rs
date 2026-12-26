// vm::child — S2 `std.process.Child`: the engine-intercepted `_spawn` and the handle dispatch.
// `super::*` == the `vm` module. Mirrors vm::fileio's File: the handle is an `Arc`'d core outside
// the heap, and every pipe syscall waits through the `HostFd` row (a pipe can wait without end),
// so a slow child never pins a core worker. `spawn` itself rides the `Offload` row (a fork/exec is
// a blocking syscall), like `net.connect`'s name lookup.

use super::core::ChildCore;
use super::*;
use crate::base::builtin_method::ChildMethod;
use std::io::{Read, Write};
use std::process::Stdio;
use std::sync::Mutex;

/// The most bytes one read of a child's stream, or of a file that can wait, allocates and returns. `n` licenses "up to
/// n", so a bigger request is answered with this many rather than a hostile allocation.
pub(super) const MAX_ONE_READ: usize = 64 * 1024 * 1024;

/// One read of up to `take` bytes from `pipe` under ITS OWN lock (empty at EOF). Generic over the two
/// `ChildStd*` types so stdout and stderr share the loop; holding the pipe's lock, never a sibling
/// pipe's, is what lets a blocked read coexist with a stdin write or a `kill` from another task.
fn read_once<T: Read>(pipe: &Mutex<Option<T>>, take: usize) -> std::io::Result<Vec<u8>> {
    let mut guard = pipe.lock().unwrap_or_else(|e| e.into_inner());
    let Some(p) = guard.as_mut() else {
        return Ok(Vec::new());
    };
    read_some(p, take)
}

/// One `read` of up to `take` bytes from `r`: what is there, empty at the end.
pub(super) fn read_some(r: &mut impl Read, take: usize) -> std::io::Result<Vec<u8>> {
    let mut buf = vec![0u8; take];
    loop {
        match r.read(&mut buf) {
            Ok(got) => {
                buf.truncate(got);
                return Ok(buf);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

impl Vm {
    /// S2 — `std.process._spawn(command, args, env, extra_env, cwd)`: allocate the `Child` handle. Intercepted in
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
        let extra_env = arg(self, 3)?
            .str_map(3)
            .map_err(|e| self.err(e.message, span))?;
        let cwd = arg(self, 4)?
            .bytes(4)
            .map_err(|e| self.err(e.message, span))?;
        let opts = crate::native::process::ChildOpts {
            changes: crate::vm::host::env_changes(&self.host.env_changes),
            env,
            extra_env,
            cwd,
        };
        let mut cmd = std::process::Command::new(&command);
        cmd.args(&argv)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Err(e) = opts.apply(&mut cmd) {
            return Ok(self.sock_err(format!("failed to run command: {e}")));
        }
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
            stdin: Mutex::new(child.stdin.take()),
            stdout: Mutex::new(child.stdout.take()),
            stderr: Mutex::new(child.stderr.take()),
            child: Mutex::new(child),
            key: core::next_poll_key(),
            pid,
        });
        let handle = Value::obj(self.heap.alloc(Obj::Child(core)));
        Ok(self.sock_ok(handle))
    }

    /// Clone out the shared [`ChildCore`] behind a `Child` handle (refcount bump), mirroring
    /// [`Vm::file_core`]. Held only for the calling method, so locking the core does not borrow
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
            | Obj::Udp(_)
            | Obj::Listener(_)
            | Obj::File(_)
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
            ChildMethod::StdWriteStdin => {
                self.arity_err(which.name(), args, 1, span)?;
                let data = self.child_bytes_arg(args, 0, which.name(), span)?;
                let len = data.len() as i64;
                let core = self.child_core(h);
                let outcome = self.wait_once(
                    Some(WaitSpec::HostFd),
                    "a child pipe write",
                    span,
                    &[],
                    move |_| {
                        let mut stdin = core.stdin.lock().unwrap_or_else(|e| e.into_inner());
                        let Some(pipe) = stdin.as_mut() else {
                            return Err("write on a closed pipe".to_string());
                        };
                        pipe.write_all(&data)
                            .and_then(|_| pipe.flush())
                            .map_err(|e| e.to_string())
                    },
                )?;
                match outcome {
                    Ok(()) => Ok(self.sock_ok(Value::int(len))),
                    Err(e) => Ok(self.sock_err(format!("stdin: {e}"))),
                }
            }
            ChildMethod::StdCloseStdin => {
                self.arity_err(which.name(), args, 0, span)?;
                let core = self.child_core(h);
                self.wait_once(
                    Some(WaitSpec::HostFd),
                    "a child pipe close",
                    span,
                    &[],
                    |_| {
                        let mut stdin = core.stdin.lock().unwrap_or_else(|e| e.into_inner());
                        stdin.take();
                    },
                )?;
                Ok(self.sock_ok(Value::nil()))
            }
            ChildMethod::StdReadStdout => self.child_read(h, args, span, true),
            ChildMethod::StdReadStderr => self.child_read(h, args, span, false),
            ChildMethod::WaitChild => {
                // `timeout_ms` is a decl default (`= 0`): the binder fills it, so the arm takes one.
                self.arity_err("wait_child", args, 1, span)?;
                let ms = match args.first() {
                    Some(v) if self.is_integral(*v) => self.int_of(*v),
                    _ => return Err(self.err("wait_child expects an int timeout_ms".into(), span)),
                };
                let timeout = (ms > 0).then_some(ms);
                let core = self.child_core(h);
                let outcome = self.wait_once(
                    Some(WaitSpec::HostFd),
                    "a child wait",
                    span,
                    &[],
                    move |_| crate::native::process::wait_child(&core.child, timeout),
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
                self.child_signal(h, "kill", libc::SIGKILL, span)
            }
            // The seam of the bodied `Child.signal`: the signal by its name in `std.signal`.
            ChildMethod::StdSignal => {
                self.arity_err("_signal", args, 1, span)?;
                let sig = self
                    .copy_arg(args[0])
                    .str(0)
                    .map_err(|e| e.message)
                    .and_then(|name| crate::native::signal::number(&name))
                    .map_err(|e| self.err(e, span))?;
                self.child_signal(h, "signal", sig, span)
            }
        }
    }

    /// Send `sig` to a child that runs. An ended child is fine, and gets nothing: its pid may be
    /// another process's by now.
    fn child_signal(
        &mut self,
        h: GcRef,
        name: &str,
        sig: std::ffi::c_int,
        span: Span,
    ) -> Result<Value, RuntimeError> {
        let core = self.child_core(h);
        let outcome =
            self.wait_once(Some(WaitSpec::HostFd), "a child signal", span, &[], |_| {
                let mut child = core.child.lock().unwrap_or_else(|e| e.into_inner());
                match child.try_wait()? {
                    Some(_) => Ok(()),
                    None => crate::native::signal::kill(child.id() as i32, sig),
                }
            })?;
        match outcome {
            Ok(()) => Ok(self.sock_ok(Value::nil())),
            Err(e) => {
                let e: std::io::Error = e;
                Ok(self.sock_err(format!("{name}: {e}")))
            }
        }
    }

    /// The `read_bytes(n)` of `Child.stdout()` / `stderr()`: up to `n` bytes (empty at EOF). One `read(2)`, not
    /// a read-until-`n`: a live child that wrote less must return rather than block for more.
    fn child_read(
        &mut self,
        h: GcRef,
        args: &[Value],
        span: Span,
        stdout: bool,
    ) -> Result<Value, RuntimeError> {
        let name = if stdout { "stdout" } else { "stderr" };
        self.arity_err(name, args, 1, span)?;
        let n = match args.first() {
            Some(v) if self.is_integral(*v) => self.int_of(*v).max(0) as u64,
            _ => return Err(self.err(format!("{name} expects an int byte count"), span)),
        };
        let take = n.min(MAX_ONE_READ as u64) as usize;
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
                if stdout {
                    read_once(&core.stdout, take).map_err(|e| e.to_string())
                } else {
                    read_once(&core.stderr, take).map_err(|e| e.to_string())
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
