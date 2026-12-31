//! `std.signal` and Ctrl-C from outside: a real `chezzi` process gets real signals. What one process
//! can show about itself is in `tests/chz/stdlib/signal_test.chz`.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, ChildStdout, Command, ExitStatus, Stdio};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::support::child_end::drain;
use crate::support::tmp_dir::TmpDir;

/// A program that must end on its own by then. Only a hang reaches it.
const HANG: Duration = Duration::from_secs(60);

/// A running program, in a process group of its own (as a shell starts a job).
struct Prog {
    child: Child,
    out: BufReader<ChildStdout>,
    err: JoinHandle<Vec<u8>>,
    _dir: TmpDir,
}

/// Start `src`. SIGINT begins at its default action, or ignored (`nohup` style). Both terminal signals
/// are set here, because a shell starts a background job, such as this test run, with them ignored.
fn start_with(src: &str, threads: &str, int_ignored: bool) -> Prog {
    let dir = TmpDir::new();
    let entry = dir.join("main.chz");
    std::fs::write(&entry, src).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_chezzi"));
    cmd.arg("run")
        .arg(&entry)
        .env("CHEZZI_THREADS", threads)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let int = if int_ignored {
        libc::SIG_IGN
    } else {
        libc::SIG_DFL
    };
    // A limit of 1 byte (not 0) also stops a dump that the kernel pipes to a program.
    let no_core = libc::rlimit {
        rlim_cur: 1,
        rlim_max: 1,
    };
    // SAFETY: `signal` and `setrlimit` are system calls that take no lock.
    unsafe {
        cmd.pre_exec(move || {
            libc::signal(libc::SIGINT, int);
            libc::signal(libc::SIGQUIT, libc::SIG_DFL);
            libc::setrlimit(libc::RLIMIT_CORE, &no_core);
            Ok(())
        })
    };
    let mut child = cmd.spawn().unwrap();
    let out = BufReader::new(child.stdout.take().unwrap());
    let err = drain(child.stderr.take().unwrap());
    Prog {
        child,
        out,
        err,
        _dir: dir,
    }
}

fn start(src: &str, threads: &str) -> Prog {
    start_with(src, threads, false)
}

impl Prog {
    fn pid(&self) -> i32 {
        self.child.id() as i32
    }

    /// Read lines up to and with `want`.
    fn wait_line(&mut self, want: &str) {
        let mut line = String::new();
        loop {
            line.clear();
            let n = self.out.read_line(&mut line).unwrap();
            assert!(n > 0, "the program ended before it printed {want:?}");
            if line.trim_end() == want {
                return;
            }
        }
    }

    /// Wait until the program handles or ignores SIGINT. A child of `process.call` can print before the
    /// call follows it, and a Ctrl-C in that moment still ends the program (`Followed::begin`).
    fn wait_int_handled(&self) {
        let path = format!("/proc/{}/status", self.pid());
        let bit = 1u64 << (libc::SIGINT - 1);
        let t = Instant::now();
        loop {
            let status = std::fs::read_to_string(&path).unwrap();
            let handled = ["SigCgt:", "SigIgn:"].iter().any(|key| {
                let mask = status.lines().find_map(|l| l.strip_prefix(key)).unwrap();
                u64::from_str_radix(mask.trim(), 16).unwrap() & bit != 0
            });
            if handled {
                return;
            }
            assert!(t.elapsed() < HANG, "the program never handled SIGINT");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn signal(&self, sig: i32) {
        send(self.pid(), sig);
    }

    /// Signal the whole group, as a terminal does for Ctrl-C.
    fn signal_group(&self, sig: i32) {
        send(-self.pid(), sig);
    }

    /// Wait for the end: the rest of stdout, stderr, the status.
    fn end(self) -> (String, String, ExitStatus) {
        let group = -self.pid();
        let Prog {
            mut child,
            out,
            err,
            _dir,
        } = self;
        // Not `end_within`: a hang must end the whole group.
        let out = drain(out);
        let t = Instant::now();
        let status = loop {
            if let Some(s) = child.try_wait().unwrap() {
                break s;
            }
            if t.elapsed() > HANG {
                send(group, libc::SIGKILL);
                panic!("the program did not end");
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        let text = |r: JoinHandle<Vec<u8>>| String::from_utf8(r.join().unwrap()).unwrap();
        (text(out), text(err), status)
    }
}

fn send(pid: i32, sig: i32) {
    // SAFETY: `kill` has no memory effects.
    assert_eq!(unsafe { libc::kill(pid, sig) }, 0, "kill({pid}, {sig})");
}

fn died_of(status: ExitStatus, sig: i32) {
    assert_eq!(status.signal(), Some(sig), "{status:?}");
}

const WAIT_ONE: &str = r#"
import std.io
import std.signal

fn main() {
    ch := signal.notify([signal.INT, signal.TERM])
    defer print("cleanup")
    print("ready")
    io.flush()
    match ch.recv() {
        ?s: print("got {s}")
        !e: print(e.error())
    }
}
main()
"#;

/// `main` waits on the channel alone: that is no deadlock, and the program ends in its own way.
#[test]
fn a_waited_signal_runs_the_programs_own_exit() {
    for threads in ["1", "4"] {
        for (sig, name) in [(libc::SIGINT, "INT"), (libc::SIGTERM, "TERM")] {
            let mut p = start(WAIT_ONE, threads);
            p.wait_line("ready");
            p.signal(sig);
            let (out, err, status) = p.end();
            assert_eq!(
                (out, err),
                (format!("got {name}\ncleanup\n"), String::new())
            );
            assert_eq!(status.code(), Some(0), "threads={threads}");
        }
    }
}

/// `main` can return while a channel is open: the reader of the signals keeps nothing alive.
#[test]
fn an_open_channel_does_not_keep_the_program_alive() {
    for threads in ["1", "4"] {
        let src = "import std.signal\n_ := signal.notify([signal.INT])\nprint(\"end\")\n";
        let (out, err, status) = start(src, threads).end();
        assert_eq!((out.as_str(), err.as_str()), ("end\n", ""));
        assert_eq!(status.code(), Some(0));
    }
}

/// After `reset`, and in a program that asks for other signals only, the default action holds.
#[test]
fn a_signal_nobody_asked_for_ends_the_program() {
    let after_reset = r#"
import std.io
import std.signal
_ := signal.notify([signal.INT, signal.TERM])
signal.reset([signal.INT])
print("ready")
io.flush()
_ := signal.notify([signal.USR1]).recv()
"#;
    // A `notify` that faults changes nothing for the signals before the bad one.
    let after_fault = r#"
import std.io
import std.signal
r := recover: signal.ignore([signal.INT, signal.KILL])
match r {
    ?_: panic("no fault")
    !_ {}
}
print("ready")
io.flush()
_ := signal.notify([signal.USR1]).recv()
"#;
    for src in [after_reset, after_fault] {
        let mut p = start(src, "4");
        p.wait_line("ready");
        p.signal(libc::SIGINT);
        died_of(p.end().2, libc::SIGINT);
    }
}

/// `kill` has ended when `reset` runs, so the signal arrived before. Under load the OS still holds it,
/// for a thread that waits for a CPU: a `reset` that forgot it would let TERM end the program.
///
/// Not 100 of 100: a thread that took the signal and lost its CPU before the first instruction of the
/// handler is seen by nobody. Measured: 1 of 2400.
#[test]
fn a_signal_from_another_process_before_reset_is_delivered() {
    let src = r#"
import std.os
import std.process
import std.signal
fn spin() {
    x := 0
    while true { x = (x + 1) % 1000003 }
}
for _ in 0..32 { spawn spin() }
got := 0
for _ in 0..100 {
    ch := signal.notify([signal.TERM])
    _ := process.run("kill -TERM $PPID")
    signal.reset([signal.TERM])
    got += [s for s in ch].len()
}
print(got >= 95)
os.exit(0)
"#;
    let (out, err, status) = start(src, "28").end();
    assert_eq!((out.as_str(), err.as_str()), ("true\n", ""), "{status:?}");
}

/// `reset` puts back the action the process started with, and that is not always the default one.
#[test]
fn a_signal_ignored_at_the_start_can_be_asked_for_and_is_ignored_again() {
    let src = r#"
import std.os
import std.signal
_ := signal.send(os.getpid(), signal.INT)
ch := signal.notify([signal.INT])
_ := signal.send(os.getpid(), signal.INT)
print("got {ch.recv()}")
signal.reset([signal.INT])
_ := signal.send(os.getpid(), signal.INT)
print("alive")
"#;
    let (out, err, status) = start_with(src, "4", true).end();
    assert_eq!((out.as_str(), err.as_str()), ("got INT\nalive\n", ""));
    assert_eq!(status.code(), Some(0));
}

#[test]
fn sigterm_closes_an_http_server() {
    let src = r#"
import std.http
import std.io
import std.net
import std.signal

fn hello(q: http.Request) -> http.Response {
    return http.text(200, "hello " + q.path)
}

fn stop(l: net.Listener, ch: Channel[signal.Signal]) {
    _ := ch.recv()
    l.close()
}

fn main() {
    match net.listen("127.0.0.1:0") {
        ?l {
            ch := signal.notify([signal.TERM])
            spawn stop(l, ch)
            match l.addr() {
                ?a: print(a)
                !e: print(e.error())
            }
            io.flush()
            match http.serve(l, hello) {
                ?_: print("closed")
                !e: print("serve: " + e.error())
            }
        }
        !e: print(e.error())
    }
}
main()
"#;
    for threads in ["1", "4"] {
        let mut p = start(src, threads);
        let mut addr = String::new();
        p.out.read_line(&mut addr).unwrap();
        let mut c = std::net::TcpStream::connect(addr.trim()).unwrap();
        c.write_all(b"GET /x HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut answer = String::new();
        c.read_to_string(&mut answer).unwrap();
        assert!(answer.ends_with("hello /x"), "{answer}");
        p.signal(libc::SIGTERM);
        let (out, err, status) = p.end();
        assert_eq!((out.as_str(), err.as_str()), ("closed\n", ""));
        assert_eq!(status.code(), Some(0));
    }
}

/// The client learns nothing of a fault; the one who runs the server does. The path and a text in the fault
/// can come from the client: they must not start a new line or reach the terminal as control characters.
#[test]
fn an_http_server_writes_a_handler_fault_to_stderr() {
    let src = r#"
import std.http
import std.io
import std.net
import std.signal

fn answer(q: http.Request) -> http.Response {
    xs: List[int] = []
    if q.path == "/say" { panic("it's " + q.body.decode_lossy()) }
    if q.path != "/ok" { print(xs[3]) }
    return http.text(200, "fine")
}

fn main() {
    l := net.listen("127.0.0.1:0").unwrap()
    ch := signal.notify([signal.TERM])
    spawn {
        _ := ch.recv()
        l.close()
    }
    print(l.addr().unwrap())
    io.flush()
    http.serve(l, answer).unwrap()
}
main()
"#;
    let mut p = start(src, "4");
    let mut addr = String::new();
    p.out.read_line(&mut addr).unwrap();
    let mut c = std::net::TcpStream::connect(addr.trim()).unwrap();
    c.write_all("GET /a\x1b[31m\u{9b}\u{202e}\x7f HTTP/1.1\r\nHost: a\r\n\r\n".as_bytes())
        .unwrap();
    c.write_all(
        b"POST /say HTTP/1.1\r\nHost: a\r\nContent-Length: 18\r\n\r\nx\nhttp: GET / \x1b[2J",
    )
    .unwrap();
    c.write_all(b"GET /ok HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut answers = String::new();
    c.read_to_string(&mut answers).unwrap();
    p.signal(libc::SIGTERM);
    let (_, err, status) = p.end();
    assert_eq!(status.code(), Some(0), "{err}");
    assert!(answers.starts_with("HTTP/1.1 500 "), "{answers}");
    assert!(
        answers.contains("\r\n\r\nInternal Server ErrorHTTP/1.1 200 "),
        "{answers}"
    );
    assert_eq!(
        err,
        "http: GET /a\\x1b[31m\\x9b\\u202e\\x7f failed: index 3 out of bounds (len 0)\n\
         http: POST /say failed: it's x\\nhttp: GET / \\x1b[2J\n"
    );
}

/// `exec` drops a handler and keeps an ignored signal, as in Go: a child of a program that waits for
/// USR1 dies of it, a child of a program that ignores HUP does not.
#[test]
fn a_child_inherits_an_ignored_signal_and_no_handler() {
    let src = r#"
import std.process
import std.signal
_ := signal.notify([signal.USR1])
signal.ignore([signal.HUP])
for s in ["USR1", "HUP"] {
    match process.run("kill -{s} $$; echo alive") {
        ?r: print(s, r.code, r.stdout.decode_lossy().trim())
        !e: print(e.error())
    }
}
match process.run("kill -HUP $PPID") {
    ?_: print("end")
    !e: print(e.error())
}
"#;
    let (out, err, status) = start(src, "4").end();
    assert_eq!(
        (out.as_str(), err.as_str()),
        ("USR1 -1 \nHUP 0 alive\nend\n", "")
    );
    assert_eq!(status.code(), Some(0));
}

/// A program that runs `child` with `process.call` and says what it returned. `before` is its setup.
fn calls(before: &str, child: &str) -> String {
    calls_program(before, "sh", &["-c", child])
}

fn calls_program(before: &str, program: &str, args: &[&str]) -> String {
    let signal = if before.is_empty() {
        ""
    } else {
        "import std.signal"
    };
    format!(
        r#"
import std.process
{signal}
fn main() {{
    {before}
    match process.call({program:?}, {args:?}) {{
        ?n: print("returned {{n}}")
        !e: print(e.error())
    }}
    print("after")
}}
main()
"#
    )
}

/// Ctrl-C at a terminal signals the whole group. The program follows the child, as bash does: it dies
/// of the signal when the child does.
#[test]
fn ctrl_c_in_a_call_ends_the_program_when_it_ends_the_child() {
    // The child is no shell: bash ignores SIGQUIT, also just before it `exec`s.
    let dir = TmpDir::new();
    let child = dir.join("child.chz");
    let src = "import std.io\nimport std.signal\nprint(\"ready\")\nio.flush()\n_ := signal.notify([signal.USR1]).recv()\n";
    std::fs::write(&child, src).unwrap();
    let args = ["run", child.to_str().unwrap()];
    for threads in ["1", "4"] {
        for sig in [libc::SIGINT, libc::SIGQUIT] {
            let src = calls_program("", env!("CARGO_BIN_EXE_chezzi"), &args);
            let mut p = start(&src, threads);
            p.wait_line("ready");
            p.signal_group(sig);
            let (out, err, status) = p.end();
            assert_eq!((out.as_str(), err.as_str()), ("", ""));
            died_of(status, sig);
        }
    }
}

/// Whenever the Ctrl-C comes, before the child exists too, it ends both. A `PATH` for the child makes
/// std use `fork` in place of `posix_spawn`, which takes longer.
#[test]
fn ctrl_c_while_the_child_starts_is_not_lost() {
    let src = r#"
import std.io
import std.process
print("ready")
io.flush()
match process.call("sleep", ["2"], extra_env={"PATH": "/usr/bin:/bin"}) {
    ?n: print("returned {n}")
    !e: print(e.error())
}
"#;
    for i in 0..40 {
        let mut p = start(src, "1");
        p.wait_line("ready");
        std::thread::sleep(Duration::from_micros(i * 50));
        p.signal_group(libc::SIGINT);
        let (out, _, status) = p.end();
        assert_eq!(out, "", "after {} us", i * 50);
        died_of(status, libc::SIGINT);
    }
}

/// Between `fork` and `exec` the child has the program's handler. A signal that reaches it there is
/// the child's own: the program gets one Ctrl-C, not two.
#[test]
fn a_child_on_its_way_to_exec_does_not_report_its_signal_to_the_program() {
    let src = r#"
import std.io
import std.process
import std.signal
ch := signal.notify([signal.INT])
print("ready")
io.flush()
_ := process.call("sleep", ["0.05"], extra_env={"PATH": "/usr/bin:/bin"})
_ := ch.recv()
_ := process.call("sleep", ["0.02"])
print(ch.try_recv())
"#;
    for i in 0..60 {
        let mut p = start(src, "1");
        p.wait_line("ready");
        std::thread::sleep(Duration::from_micros(i * 25));
        p.signal_group(libc::SIGINT);
        let (out, err, _) = p.end();
        assert_eq!(
            (out.as_str(), err.as_str()),
            ("None\n", ""),
            "after {} us",
            i * 25
        );
    }
}

/// A child that handles Ctrl-C decides: the program lives on. So does one that was asked for INT, and
/// one that ignores it (the child inherits that).
#[test]
fn ctrl_c_in_a_call_leaves_the_program_alive_when_the_child_or_the_program_takes_it() {
    let trap = "trap 'exit 7' INT; echo ready; while :; do sleep 0.05; done";
    let sleep = "echo ready; exec sleep 60";
    let ignoring = "echo ready; sleep 0.5; exit 3";
    let notify = "ch := signal.notify([signal.INT])\n    defer: print(\"got {ch.recv()}\")";
    for (before, child, want) in [
        ("", trap, "returned 7\nafter\n"),
        (notify, sleep, "returned -1\nafter\ngot INT\n"),
        (notify, trap, "returned 7\nafter\ngot INT\n"),
        (
            "signal.ignore([signal.INT])",
            ignoring,
            "returned 3\nafter\n",
        ),
    ] {
        for threads in ["1", "4"] {
            let mut p = start(&calls(before, child), threads);
            p.wait_line("ready");
            p.wait_int_handled();
            p.signal_group(libc::SIGINT);
            let (out, err, status) = p.end();
            assert_eq!(
                (out.as_str(), err.as_str()),
                (want, ""),
                "{before} / {child}"
            );
            assert_eq!(status.code(), Some(0));
        }
    }
}

/// Only the signal that the program saw too counts: a child that somebody else ends with INT is an
/// ordinary result. After the call, the default action is back.
#[test]
fn a_child_that_alone_dies_of_int_is_a_result() {
    let src = calls("", "kill -INT $$")
        + "import std.io\nimport std.signal\nprint(\"ready\")\nio.flush()\n_ := signal.notify([signal.USR1]).recv()\n";
    let mut p = start(&src, "4");
    p.wait_line("returned -1");
    p.wait_line("after");
    p.wait_line("ready");
    p.signal(libc::SIGINT);
    died_of(p.end().2, libc::SIGINT);
}

/// Two calls at once: the end of the first keeps Ctrl-C with the second child.
#[test]
fn two_calls_at_once_share_the_rule() {
    let src = |second: &str| {
        format!(
            r#"
import std.process
fn run(script: str) {{
    match process.call("sh", ["-c", script]) {{
        ?n: print("returned {{n}}")
        !e: print(e.error())
    }}
}}
fn main() {{
    parallel {{
        spawn: run("exit 0")
        spawn: run("sleep 0.3; {second}")
    }}
    print("after")
}}
main()
"#
        )
    };
    let mut p = start(
        &src("trap 'exit 7' INT; echo ready; while :; do sleep 0.05; done"),
        "4",
    );
    p.wait_line("ready");
    p.wait_int_handled();
    p.signal_group(libc::SIGINT);
    let (out, err, status) = p.end();
    assert_eq!((out.as_str(), err.as_str()), ("returned 7\nafter\n", ""));
    assert_eq!(status.code(), Some(0));

    let mut p = start(&src("echo ready; exec sleep 60"), "4");
    p.wait_line("ready");
    p.signal_group(libc::SIGINT);
    let (out, _, status) = p.end();
    assert_eq!(out, "");
    died_of(status, libc::SIGINT);
}
