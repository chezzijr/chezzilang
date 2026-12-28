//! `std._request.start` — a request whose bodies are streams. A thread runs it with
//! [`request::send`], since `ureq` blocks, and talks to the program through two pipes:
//!
//! * up, the request body: frames of an 8-byte length (big-endian) and that many bytes. The frame of
//!   length 0 is the end. A pipe that closes before it means that the program gave up, so the body is
//!   never ended as if it were whole. The program also compares the body with its `content-length`:
//!   `ureq` reads no further than that.
//! * down, the response: frames of a kind byte, a 4-byte length (big-endian) and the bytes. The kinds
//!   are [`HEAD`], [`BODY`], [`END`] and [`ERROR`]; one of the last two is the last frame.
//!
//! The program holds its ends as `Fd`s of `std._fd`, so a wait parks the task, and a cancel or a close
//! ends it. When the down end closes, by `close` or by the garbage collector, the thread ends too: a
//! write to the pipe fails, and [`ureq::Agent::shutdown`] ends a wait on the network. A name lookup and
//! a connect go on until their own limit.

use super::fd::{Backing, socket_ret};
use super::request::{self, Req, ReqBody};
use super::socket_fd::StreamFd;
use super::{Host, HostError, NativeRet, expect_args, result_of};
use std::io::{self, Error, ErrorKind, PipeReader, PipeWriter, Read, Write};
use ureq::Agent;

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
