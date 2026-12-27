//! VM: a call of a native on an open fd (`std._fd`, `Kind::Fd`): it runs detached from the GC, waits
//! as its fd does, and parks when it answers `NativeRet::Park`. `super::*` is the parent module.

use super::call::STEP_PROTO;
use super::host::{ArgCopy, DoorHost, VmHost};
use super::*;
use crate::native::{NativeFn, NativeRet};

impl Vm {
    /// Call the [`crate::native::Kind::Fd`] native `func`, whose callable value is `callee`.
    pub(super) fn call_fd_native(
        &mut self,
        callee: Value,
        func: NativeFn,
        args: Vec<Value>,
        span: Span,
    ) -> Result<Value, RuntimeError> {
        self.sched_seed_point();
        // The latch says that this call parked and runs again; then its own limit is judged first.
        let r = match self.poll_limit.is_some() {
            true => match self.poll_timeout_check(span) {
                Ok(true) => Ok(self.sock_err("timeout")),
                Ok(false) => self.run_fd_native(callee, func, args, span),
                Err(e) => Err(e),
            },
            false => self.run_fd_native(callee, func, args, span),
        };
        self.drop_poll_latch();
        r
    }

    fn run_fd_native(
        &mut self,
        callee: Value,
        func: NativeFn,
        args: Vec<Value>,
        span: Span,
    ) -> Result<Value, RuntimeError> {
        let writes_before = self.stdout_writes;
        // A console `Fd` never waits (its write is a push to the sink), so it runs attached.
        if self.is_console_fd(&args) {
            let raw = func(&mut VmHost { vm: self, args });
            return self.native_result(raw, writes_before, span);
        }
        // The door body reads copies of the args, so the door pins nothing.
        let copies = self.copy_args(&args);
        // A park needs them again.
        let again = self.is_pollable_fd(&args).then(|| copies.clone());
        let row = WaitSpec::of_fd(self.fd_waits(&copies));
        // What an fd op did is never dropped for a halt: the next checkpoint delivers it.
        let raw = self.wait_once(row, "a FIFO or pipe syscall", span, &[], |door| {
            func(&mut DoorHost::of_native(door, copies))
        })?;
        match (raw, again) {
            (Ok(NativeRet::Park { limit_ms }), Some(copies)) => {
                self.park_fd_native(callee, func, args, copies, limit_ms, span)
            }
            (raw, _) => self.native_result(raw, writes_before, span),
        }
    }

    /// The fd of the first arg has nothing to read: park until it has, then the call runs again. Under
    /// a host frame it waits in place.
    fn park_fd_native(
        &mut self,
        callee: Value,
        func: NativeFn,
        args: Vec<Value>,
        copies: Vec<ArgCopy>,
        limit_ms: Option<i64>,
        span: Span,
    ) -> Result<Value, RuntimeError> {
        let (poll_once, deadline) = self.latch_timeout(limit_ms);
        if poll_once {
            return Ok(self.sock_err("timeout"));
        }
        let interest = poller::Interest::Read;
        let core = copies[0]
            .clone()
            .fd(0)
            .map_err(|e| self.err(e.message, span))?;
        let poll = core.poll.as_ref().expect("a pollable fd");
        let target = PollPark {
            key: poll.key,
            fd: poll.fd,
            interest,
            in_flight: Arc::clone(&poll.in_flight),
            closed: Arc::clone(&core.closed),
            deadline,
        };
        if let Some(v) = self.park_on_fd(target, span, |vm| vm.rerun_call(callee, &args, span))? {
            return Ok(v); // parked (sentinel; `poll_park` gates the result-push)
        }
        let row = WaitSpec::Socket;
        self.demote_block_socket(row, poll.fd, interest, deadline, span, move |vm| {
            let copies = copies.clone();
            let writes_before = vm.stdout_writes;
            let raw = vm.wait_door(&[], |door| func(&mut DoorHost::of_native(door, copies)));
            match raw {
                Ok(NativeRet::Park { .. }) => SockPoll::WouldBlock,
                raw => SockPoll::Ready(vm.native_result(raw, writes_before, span)),
            }
        })
    }

    /// Call `callee` on `args` again on resume. The op that made the call may be any (`Op::Call`, a
    /// module member through `CallMethod`, a loop's step), so the call moves to a step frame, whose
    /// return pushes the result where the op's own would be.
    fn rerun_call(&mut self, callee: Value, args: &[Value], span: Span) {
        if self.frames.last().is_some_and(|f| f.proto == STEP_PROTO) {
            self.push(callee);
            self.stack.extend_from_slice(args);
            self.rewind_op();
        } else {
            self.push_call_step(callee, args, RetAction::Push, span);
        }
    }

    /// Is the first argument a console `Fd` (`std._fd.console`)?
    fn is_console_fd(&self, args: &[Value]) -> bool {
        self.fd_arg(args).is_some_and(|core| core.is_console())
    }

    fn is_pollable_fd(&self, args: &[Value]) -> bool {
        self.fd_arg(args).is_some_and(|core| core.poll.is_some())
    }

    fn fd_arg(&self, args: &[Value]) -> Option<&crate::native::fd::FdCore> {
        if let Obj::Fd(core) = self.heap.get(args.first()?.as_obj()?) {
            return Some(core);
        }
        None
    }

    /// Can the native called with `args` wait without end? Its `Fd` knows; an open has a path instead,
    /// whose stat runs through the door too.
    fn fd_waits(&mut self, args: &[ArgCopy]) -> bool {
        let Some(first) = args.first() else {
            return false;
        };
        if let Ok(fd) = first.clone().fd(0) {
            return fd.waits;
        }
        first.clone().bytes(0).is_ok_and(|path| {
            let path = crate::native::fs::bytes_path(&path);
            self.wait_door(&[], |_| crate::native::fd::path_waits(&path))
        })
    }
}
