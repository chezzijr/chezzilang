//! The thread of a request: `ureq` blocks, and a task of the program must not. The program holds an
//! `Fd` of `std._fd`, so a wait parks the task, and a cancel or a close ends it. When that `Fd` closes,
//! by `close` or by the garbage collector, the thread ends too: [`ureq::Agent::shutdown`] ends a wait
//! on the network. A name lookup and a connect go on until their own limit.
//!
//! `std._request.send` and `finish` are a request whose bodies are held in memory: [`HeldReply`].
//!
//! `std._request.start` is a request whose bodies are streams. The thread runs it with
//! [`request::send`] and talks to the program through two pipes:
//!
//! * up, the request body: frames of an 8-byte length (big-endian) and that many bytes. The frame of
//!   length 0 is the end. A pipe that closes before it means that the program gave up, so the body is
//!   never ended as if it were whole. The program also compares the body with its `content-length`:
//!   `ureq` reads no further than that.
//! * down, the response: frames of a kind byte, a 4-byte length (big-endian) and the bytes. The kinds
//!   are [`HEAD`], [`BODY`], [`END`] and [`ERROR`]; one of the last two is the last frame.
//!
//! The down end is the one whose close ends the thread.

use super::fd::{Backing, Interest, io_ret, locked, os_error, socket_ret};
use super::file_fd::closed;
use super::request::{self, Req, ReqBody};
use super::socket_fd::StreamFd;
use super::{Host, HostError, NativeRet, expect_args, result_of};
use std::io::{self, Error, ErrorKind, PipeReader, PipeWriter, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::ThreadId;
use std::time::Duration;
use ureq::Agent;

/// The threads that wait for a held request. The last one used is the first one taken, so calls in a
/// row share a connection.
static IDLE: Mutex<Vec<Worker>> = Mutex::new(Vec::new());

/// The most threads in [`IDLE`] (Go's `MaxIdleConns`).
const MAX_IDLE: usize = 100;

/// How long a thread waits for a request: then its agent would use none of its connections again
/// (`ureq`'s `max_idle_age`).
const MAX_IDLE_AGE: Duration = Duration::from_secs(15);

/// A thread that runs one held request at a time. Its agent is its own, as a shutdown closes every
/// connection of an agent.
#[derive(Clone)]
struct Worker {
    thread: ThreadId,
    agent: Agent,
    jobs: Sender<Job>,
}

struct Job {
    req: Req,
    body: Vec<u8>,
    state: Arc<Mutex<Reply>>,
    /// It closes when the answer is in `state`.
    end: PipeWriter,
}

impl Worker {
    /// The last one that became idle, or a new one.
    fn take() -> io::Result<Worker> {
        if let Some(worker) = locked(&IDLE).pop() {
            return Ok(worker);
        }
        let (jobs, inbox) = mpsc::channel();
        let agent = request::new_agent();
        let (own_agent, own_jobs) = (agent.clone(), jobs.clone());
        let thread = std::thread::Builder::new()
            .name("http-held".into())
            .spawn(move || {
                let me = Worker {
                    thread: std::thread::current().id(),
                    agent: own_agent,
                    jobs: own_jobs,
                };
                while let Some(job) = me.next(&inbox) {
                    if !me.run(job) {
                        return;
                    }
                }
            })?;
        Ok(Worker {
            thread: thread.thread().id(),
            agent,
            jobs,
        })
    }

    /// The next request, or `None` when this thread was idle for too long.
    fn next(&self, inbox: &Receiver<Job>) -> Option<Job> {
        if let Ok(job) = inbox.recv_timeout(MAX_IDLE_AGE) {
            return Some(job);
        }
        let mut idle = locked(&IDLE);
        if let Some(at) = idle.iter().position(|w| w.thread == self.thread) {
            idle.remove(at);
            return None;
        }
        drop(idle);
        // A call has taken this worker, so its request comes.
        inbox.recv().ok()
    }

    /// Run `job`. Can this worker run another one?
    fn run(&self, job: Job) -> bool {
        let Job {
            req,
            body,
            state,
            end,
        } = job;
        let ret = catch_unwind(AssertUnwindSafe(|| request::run(&self.agent, &req, &body)));
        let mut state = locked(&state);
        let mut again = false;
        if matches!(*state, Reply::Waiting(_)) {
            *state = Reply::Done(match ret {
                Ok(ret) => {
                    // Idle before the answer can be seen, so the next call finds this worker.
                    let mut idle = locked(&IDLE);
                    again = idle.len() < MAX_IDLE;
                    if again {
                        idle.push(self.clone());
                    }
                    ret
                }
                Err(_) => NativeRet::Err(format!("{}: the request panicked", req.url)),
            });
        }
        drop(state);
        drop(end);
        again
    }
}

/// The answer to a held request. It is in memory, and a pipe that hangs up says when it is there.
#[derive(Debug)]
pub struct HeldReply {
    state: Arc<Mutex<Reply>>,
    ended: PipeReader,
}

#[derive(Debug)]
enum Reply {
    /// The worker runs the request with this agent.
    Waiting(Agent),
    Done(NativeRet),
    /// Taken by `finish`, or closed before the answer came.
    Over,
}

impl HeldReply {
    fn start(req: Req, body: Vec<u8>) -> io::Result<HeldReply> {
        let (ended, end) = io::pipe()?;
        let worker = Worker::take()?;
        let state = Arc::new(Mutex::new(Reply::Waiting(worker.agent)));
        let reply = HeldReply {
            state: Arc::clone(&state),
            ended,
        };
        let job = Job {
            req,
            body,
            state,
            end,
        };
        worker
            .jobs
            .send(job)
            .map_err(|_| Error::other("the thread of the request has ended"))?;
        Ok(reply)
    }

    /// The fd that is ready to read once the answer is there.
    pub(super) fn end_fd(&self) -> RawFd {
        self.ended.as_raw_fd()
    }
}

impl Drop for HeldReply {
    fn drop(&mut self) {
        // One lock: either the worker is idle again, or its agent is shut down here and it ends.
        let was = std::mem::replace(&mut *locked(&self.state), Reply::Over);
        if let Reply::Waiting(agent) = was {
            agent.shutdown();
        }
    }
}

/// `send(method, url, body, headers, timeout_ms, follow)`: the [`HeldReply`] of the request.
pub(super) fn send(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "send", 6)?;
    let req = Req::from_args(h, [3, 4, 5])?;
    let body = h.arg_bytes(2)?;
    Ok(io_ret(HeldReply::start(req, body), |r| {
        socket_ret(Backing::Reply(r))
    }))
}

/// `finish(reply)`: the response, once, or a park until it is there.
pub(super) fn finish(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "finish", 1)?;
    let core = h.arg_fd(0)?;
    let state = match locked(&core.inner).as_ref() {
        None => closed(),
        Some(Backing::Reply(reply)) => Ok(Arc::clone(&reply.state)),
        Some(
            Backing::File(_)
            | Backing::Stdout
            | Backing::Stderr
            | Backing::Datagram(_)
            | Backing::Stream(_)
            | Backing::Listener(_)
            | Backing::Borrowed(_)
            | Backing::Process(_),
        ) => os_error(libc::EBADF),
    };
    let state = match state {
        Ok(state) => state,
        Err(e) => return Ok(NativeRet::Err(e.to_string())),
    };
    let mut state = locked(&state);
    if matches!(*state, Reply::Waiting(_)) {
        return Ok(NativeRet::Park {
            interest: Interest::Read,
            limit_ms: None,
        });
    }
    Ok(match std::mem::replace(&mut *state, Reply::Over) {
        Reply::Done(ret) => ret,
        Reply::Waiting(_) | Reply::Over => NativeRet::Err("the response was taken".into()),
    })
}

/// `<status>\n`, then `<name>: <value>\n` per header.
const HEAD: u8 = b'H';
/// Some bytes of the body.
const BODY: u8 = b'B';
/// The body is whole. The frame is empty.
const END: u8 = b'E';
/// The text of the error that ended the request.
const ERROR: u8 = b'X';

/// The most bytes of one [`BODY`] frame: what a pipe holds on Linux.
const BLOCK: usize = 65536;

/// `start(method, url, headers, body, length, timeout_ms, follow)`: `(up, down)`. `body`: does the
/// program send one? `length`: its length, or -1 when that is not known.
pub(super) fn start(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "start", 7)?;
    let req = Req::from_args(h, [2, 5, 6])?;
    let has_body = h.arg_bool(3)?;
    let length = u64::try_from(h.arg_int(4)?).ok();
    let started = spawn(req, has_body, length).map_err(|e| e.to_string());
    Ok(result_of(started, |(up, down)| {
        NativeRet::Tuple(vec![
            socket_ret(Backing::Stream(up)),
            socket_ret(Backing::Stream(down)),
        ])
    }))
}

fn spawn(req: Req, has_body: bool, length: Option<u64>) -> io::Result<(StreamFd, StreamFd)> {
    let (up_read, up) = io::pipe()?;
    let (down, mut down_write) = io::pipe()?;
    // Its own: a shutdown closes every connection of an agent.
    let agent = request::new_agent();
    let ends = (
        StreamFd::pipe(up)?,
        StreamFd::pipe_then(down, {
            let agent = agent.clone();
            move || agent.shutdown()
        })?,
    );
    std::thread::Builder::new()
        .name("http-exchange".into())
        .spawn(move || {
            let body = has_body.then(|| Upload {
                pipe: up_read,
                left: 0,
                ended: false,
            });
            let (kind, text) = match exchange(&agent, &req, body, length, &mut down_write) {
                Ok(()) => (END, String::new()),
                Err(e) => (ERROR, e),
            };
            // It fails when the program has closed its end: nobody waits for it.
            let _ = frame(&mut down_write, kind, text.as_bytes());
        })?;
    Ok(ends)
}

/// Send `req` and pass its response on to `down`, up to the end of the body.
fn exchange(
    agent: &Agent,
    req: &Req,
    body: Option<Upload>,
    length: Option<u64>,
    down: &mut PipeWriter,
) -> Result<(), String> {
    let body = match body {
        Some(b) => ReqBody::Stream(Box::new(b), length),
        None => req.held(b""),
    };
    let resp = request::send(agent, req, body).map_err(|e| request::transport_msg(&req.url, &e))?;
    let mut head = format!("{}\n", resp.status().as_u16());
    for (k, v) in request::header_pairs(&resp) {
        head.push_str(&format!("{k}: {v}\n"));
    }
    let failed = |e: Error| format!("failed to read response body: {e}");
    frame(down, HEAD, head.as_bytes()).map_err(failed)?;
    let mut body = resp.into_body().into_reader();
    let mut buf = vec![0; BLOCK];
    loop {
        match body.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => frame(down, BODY, &buf[..n]).map_err(failed)?,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(failed(e)),
        }
    }
}

/// Write one frame of the down pipe.
fn frame(down: &mut PipeWriter, kind: u8, data: &[u8]) -> io::Result<()> {
    let mut out = Vec::with_capacity(5 + data.len());
    out.push(kind);
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(data);
    down.write_all(&out)
}

/// The request body, as the up pipe brings it.
struct Upload {
    pipe: PipeReader,
    /// What is left of the frame at hand.
    left: u64,
    ended: bool,
}

impl Read for Upload {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.ended || buf.is_empty() {
            return Ok(0);
        }
        let gave_up = || Error::new(ErrorKind::UnexpectedEof, "the request body was not ended");
        if self.left == 0 {
            let mut len = [0; 8];
            self.pipe.read_exact(&mut len).map_err(|_| gave_up())?;
            self.left = u64::from_be_bytes(len);
        }
        if self.left == 0 {
            self.ended = true;
            return Ok(0);
        }
        let most = buf.len().min(self.left.min(BLOCK as u64) as usize);
        let n = self.pipe.read(&mut buf[..most])?;
        if n == 0 {
            return Err(gave_up());
        }
        self.left -= n as u64;
        Ok(n)
    }
}
