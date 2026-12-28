//! The end of a child process whose pipes a test reads. Both pipes are read while the child runs: a
//! child that fills a pipe blocks on its write and looks like a hang, and Linux gives a user with
//! many open pipes 8 KB ones. Include it with `#[path = "support/child_end.rs"] mod child_end;`.
//!
//! The poll loop lives here and not in a `#[test]` body, so `tests/no_wall_clock_ratio_gates.rs`
//! lists no test for it.

use std::io::Read;
use std::process::{Child, ExitStatus, Output};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Wait for `child` and return its status, stdout and stderr. `None` = it was still running after
/// `limit` and was killed; the text is then what it wrote until that. A pipe that `child` does not
/// have, or that the caller took, gives an empty text.
#[allow(dead_code)] // a file that needs only `drain` includes this one too
pub fn end_within(mut child: Child, limit: Duration) -> (Option<ExitStatus>, String, String) {
    let out = child.stdout.take().map(drain);
    let err = child.stderr.take().map(drain);
    let deadline = Instant::now() + limit;
    let status = loop {
        if let Some(s) = child.try_wait().expect("try_wait") {
            break Some(s);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let text = |reader: Option<JoinHandle<Vec<u8>>>| {
        let bytes = reader.map_or(Vec::new(), |r| r.join().expect("pipe reader"));
        match status {
            Some(_) => String::from_utf8(bytes).expect("the child wrote UTF-8"),
            // The kill can cut a character in half.
            None => String::from_utf8_lossy(&bytes).into_owned(),
        }
    };
    (status, text(out), text(err))
}

/// [`end_within`] as an `Output`; `None` means that `child` was killed for outliving `limit`.
#[allow(dead_code)]
pub fn output_within(child: Child, limit: Duration) -> Option<Output> {
    let (status, out, err) = end_within(child, limit);
    status.map(|status| Output {
        status,
        stdout: out.into_bytes(),
        stderr: err.into_bytes(),
    })
}

/// Read `pipe` to its end on a thread of its own.
pub fn drain(mut pipe: impl Read + Send + 'static) -> JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        pipe.read_to_end(&mut bytes).expect("read the child's pipe");
        bytes
    })
}
