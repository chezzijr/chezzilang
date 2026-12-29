//! `request.stream` and the held calls (`request.get`) where a Chezzi server cannot judge them: the
//! bytes of an upload on the wire, a server that answers early, a wait that is cut from outside, the
//! thread of a request, which must end when nobody wants the response, and the connections that held
//! calls keep. `tests/chz/stdlib/request_stream_test.chz` has the rest.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

/// Run `chezzi <verb> [flags] <file>` on `src`, for at most a minute.
fn chezzi(name: &str, args: &[&str], src: &str) -> Output {
    let dir = std::env::temp_dir().join(format!("chezzi_stream_{name}_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("p_test.chz");
    std::fs::write(&file, src).unwrap();
    let out = Command::new("timeout")
        .arg("60")
        .arg(env!("CARGO_BIN_EXE_chezzi"))
        .args(args)
        .arg(&file)
        .stdin(Stdio::null())
        .output()
        .expect("run chezzi");
    let _ = std::fs::remove_dir_all(&dir);
    assert_ne!(out.status.code(), Some(124), "{name}: the program hangs");
    out
}

fn stdout(name: &str, src: &str) -> String {
    let out = chezzi(name, &["run"], src);
    assert!(
        out.status.success(),
        "{name}: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// Read until the bytes end in `end`.
fn read_to(s: &mut TcpStream, end: &[u8]) -> Vec<u8> {
    let mut got = Vec::new();
    let mut byte = [0];
    while !got.ends_with(end) {
        assert_eq!(s.read(&mut byte).unwrap(), 1, "EOF after {got:?}");
        got.push(byte[0]);
    }
    got
}

/// A server for one connection. The listener lives as long as the thread, so a second connection
/// waits and does not fail.
fn serve(f: impl FnOnce(TcpStream) + Send + 'static) -> (String, std::thread::JoinHandle<()>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", l.local_addr().unwrap());
    let t = std::thread::spawn(move || {
        let (s, _) = l.accept().unwrap();
        s.set_read_timeout(Some(Duration::from_secs(50))).unwrap();
        f(s);
    });
    (url, t)
}

const UPLOAD: &str =
    "import std.io\nimport std.request\nb := io.Buffer()\nb.write(\"hello\").unwrap()\n";

/// Go: `te=[chunked]` for a body of unknown length.
#[test]
fn an_upload_without_a_length_is_chunked() {
    let (url, server) = serve(|mut s| {
        let all = read_to(&mut s, b"\r\n0\r\n\r\n");
        let all = String::from_utf8(all).unwrap();
        let (head, body) = all.split_once("\r\n\r\n").unwrap();
        assert!(head.contains("transfer-encoding: chunked"), "{head}");
        assert!(!head.contains("content-length"), "{head}");
        assert_eq!(body, "5\r\nhello\r\n0\r\n\r\n");
        s.write_all(b"HTTP/1.1 204 No Content\r\n\r\n").unwrap();
    });
    let src =
        format!("{UPLOAD}print(request.stream(\"POST\", \"{url}\", body=?b).unwrap().status)\n");
    assert_eq!(stdout("chunked", &src), "204\n");
    server.join().unwrap();
}

/// The headers of the caller do not change the framing.
#[test]
fn an_upload_with_a_length_has_a_content_length() {
    let (url, server) = serve(|mut s| {
        let head = String::from_utf8(read_to(&mut s, b"\r\n\r\n")).unwrap();
        assert_eq!(head.matches("content-length").count(), 1, "{head}");
        assert!(head.contains("content-length: 5\r\n"), "{head}");
        assert!(!head.contains("chunked"), "{head}");
        assert_eq!(read_to(&mut s, b"hello"), b"hello");
        s.write_all(b"HTTP/1.1 204 No Content\r\n\r\n").unwrap();
    });
    let src = format!(
        "{UPLOAD}h := {{\"Transfer-Encoding\": \"chunked\", \"Content-Length\": \"9\"}}\nprint(request.stream(\"POST\", \"{url}\", body=?b, length=?5, headers=h).unwrap().status)\n"
    );
    assert_eq!(stdout("length", &src), "204\n");
    server.join().unwrap();
}

/// Go: `307 with a stream body: 307 <nil>`; a 303 goes on as a GET.
#[test]
fn a_307_after_a_streamed_body_is_the_response_and_a_303_is_followed() {
    for (code, want) in [
        (307, "307 moved\n"),
        (308, "308 moved\n"),
        (303, "200 GET\n"),
    ] {
        let (url, server) = serve(move |mut s| {
            read_to(&mut s, b"0\r\n\r\n");
            write!(
                s,
                "HTTP/1.1 {code} X\r\nLocation: /to\r\nContent-Length: 5\r\n\r\nmoved"
            )
            .unwrap();
            if code == 303 {
                let head = String::from_utf8(read_to(&mut s, b"\r\n\r\n")).unwrap();
                assert!(head.starts_with("GET /to "), "{head}");
                assert!(!head.contains("chunked"), "{head}");
                s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nGET")
                    .unwrap();
            }
        });
        let src = format!(
            "{UPLOAD}r := request.stream(\"POST\", \"{url}\", body=?b).unwrap()\nprint(r.status, r.body.read_text().unwrap())\n"
        );
        assert_eq!(stdout(&format!("r{code}"), &src), want);
        server.join().unwrap();
    }
}

/// An endless upload. `limit` ends the call.
fn endless(url: &str, limit: &str) -> String {
    format!(
        "import std.io\nimport std.request\nstruct Zeros(io.Reader) {{\n    fn read_bytes(self, n: int) -> bytes! {{\n        return ?bytes.from_iter(bytearray.zeroed(n))\n    }}\n}}\nmatch request.stream(\"POST\", \"{url}\", body=?Zeros(){limit}) {{\n    ?r: print(r.status)\n    !e: print(\"error\")\n}}\n"
    )
}

/// The server answers after the head and takes no body: it closes, or it stays and the timeout ends
/// the call. The body has no end, so a client that only sends would never come back.
#[test]
fn a_server_that_answers_before_the_upload_ends_does_not_hang_the_program() {
    for (name, stays, limit) in [("closes", false, ""), ("stays", true, ", timeout_ms=700")] {
        let (url, server) = serve(move |mut s| {
            read_to(&mut s, b"\r\n\r\n");
            s.write_all(b"HTTP/1.1 413 Content Too Large\r\nContent-Length: 2\r\n\r\nno")
                .unwrap();
            if stays {
                // It reads nothing more. The write fails once the client is gone.
                while s.write_all(b"x").is_ok() {
                    std::thread::park_timeout(Duration::from_millis(20));
                }
            }
        });
        let out = stdout(name, &endless(&url, limit));
        assert!(out == "error\n" || out == "413\n", "{name}: {out}");
        server.join().unwrap();
    }
}

/// Read what the client still sends, until it is gone.
fn until_gone(mut s: TcpStream) {
    loop {
        match s.read(&mut [0; 64]) {
            Ok(0) => return,
            Ok(_) => {}
            Err(e) => {
                assert_ne!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock,
                    "the client must close"
                );
                return;
            }
        }
    }
}

/// A server that sends a head, 3 of 100 bytes, and then waits for the client to go.
fn stuck() -> (String, std::thread::JoinHandle<()>) {
    serve(|mut s| {
        read_to(&mut s, b"\r\n\r\n");
        s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nabc")
            .unwrap();
        until_gone(s);
    })
}

/// The fault of one task cancels the read of the other.
#[test]
fn a_cancelled_task_ends_a_read_that_waits() {
    let (url, server) = stuck();
    let src = format!(
        "import std.request\nr := request.stream(\"GET\", \"{url}\").unwrap()\nr.body.read_bytes(3).unwrap()\nout := recover {{\n    parallel {{\n        spawn {{ _ := r.body.read_bytes(1) }}\n        spawn {{ panic(\"stop\") }}\n    }}\n}}\nmatch out {{\n    ?_: print(\"no error\")\n    !e: print(e.error())\n}}\n"
    );
    assert_eq!(stdout("cancel", &src), "stop\n");
    server.join().unwrap();
}

#[test]
fn the_time_limit_of_a_test_ends_a_read_that_waits() {
    let (url, server) = stuck();
    let src = format!(
        "import std.request\ntest fn waits() {{\n    r := request.stream(\"GET\", \"{url}\").unwrap()\n    _ := r.body.read_all()\n}}\n"
    );
    let out = chezzi("limit", &["test", "--timeout=1000"], &src);
    let text = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success() && text.contains("waits"), "{text}");
    server.join().unwrap();
}

/// `threads()`: how many threads of requests there are.
#[cfg(target_os = "linux")]
const THREADS: &str = "import std.fs\nimport std.io\nimport std.request\nfn threads() -> int {\n    n := 0\n    for t in fs.list_dir(\"/proc/self/task\").unwrap() {\n        name := io.read_file(\"/proc/self/task/{t}/comm\") ?? \"\"\n        if name.starts_with(\"http-\") { n += 1 }\n    }\n    return n\n}\n";

/// The thread waits on the network for a server that says nothing more. `close` ends it, and so does
/// the garbage collector once nobody holds the response.
#[cfg(target_os = "linux")]
#[test]
fn the_thread_of_a_request_ends_with_its_response() {
    for (name, end) in [
        ("close", "    r.close()\n"),
        ("dropped", "    print(r.status)\n"),
    ] {
        let (url, server) = stuck();
        let src = format!(
            "{THREADS}fn use() {{\n    r := request.stream(\"GET\", \"{url}\").unwrap()\n    r.body.read_bytes(3).unwrap()\n    assert threads() == 1\n{end}}}\nuse()\nwhile threads() > 0 {{ _ := [\"{{i}}\" for i in 0..20000] }}\nprint(\"gone\")\n"
        );
        let out = stdout(name, &src);
        assert!(out.ends_with("gone\n"), "{name}: {out}");
        server.join().unwrap();
    }
}

/// A server that reads the request and says nothing, then waits for the client to go.
fn silent() -> (String, std::thread::JoinHandle<()>) {
    serve(|mut s| {
        read_to(&mut s, b"\r\n\r\n");
        until_gone(s);
    })
}

/// A held call waits for the head, or inside the body. The fault of a sibling ends it at once, and its
/// thread too, which the first call has left idle. The next call works.
#[cfg(target_os = "linux")]
#[test]
fn a_fault_of_a_sibling_ends_a_held_call() {
    for (name, call) in [
        ("get", "request.get(\"URL\")"),
        ("post", "request.post(\"URL\", \"hello\")"),
    ] {
        for (at, server) in [("head", silent as fn() -> _), ("body", stuck)] {
            let ((url, server), (ok, _)) = (server(), keep_alive());
            let call = call.replace("URL", &url);
            let src = format!(
                "{THREADS}import std.time\nrequest.get(\"{ok}\").unwrap()\nassert threads() == 1\nt := time.monotonic()\nout := recover {{\n    parallel {{\n        spawn {{ _ := {call} }}\n        spawn {{\n            time.sleep_ms(200)\n            panic(\"stop\")\n        }}\n    }}\n}}\nassert time.monotonic() - t < 5.0, \"the call was not cut\"\nmatch out {{\n    ?_: print(\"no error\")\n    !e: print(e.error())\n}}\nwhile threads() > 0 {{ time.sleep_ms(5) }}\nprint(request.get(\"{ok}\").unwrap().status)\n"
            );
            assert_eq!(stdout(&format!("{name}_{at}"), &src), "stop\n200\n");
            server.join().unwrap();
        }
    }
}

#[test]
fn the_time_limit_of_a_test_ends_a_held_call() {
    let (url, server) = silent();
    let src =
        format!("import std.request\ntest fn waits() {{\n    _ := request.get(\"{url}\")\n}}\n");
    let out = chezzi("held_limit", &["test", "--timeout=300"], &src);
    let text = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
    assert!(text.contains("TIMED-OUT waits"), "{text}");
    // A call that is not cut leaves the server waiting until its own limit, and it panics.
    server.join().unwrap();
}

/// A server that answers every request on every connection with the number of connections so far.
fn keep_alive() -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", l.local_addr().unwrap());
    let count = std::sync::Arc::new(AtomicUsize::new(0));
    let seen = std::sync::Arc::clone(&count);
    std::thread::spawn(move || {
        while let Ok((mut s, _)) = l.accept() {
            seen.fetch_add(1, Ordering::SeqCst);
            std::thread::spawn(move || {
                let mut got = Vec::new();
                let mut byte = [0];
                while matches!(s.read(&mut byte), Ok(1)) {
                    got.push(byte[0]);
                    if got.ends_with(b"\r\n\r\n") {
                        got.clear();
                        let sent = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
                        if sent.is_err() {
                            return;
                        }
                    }
                }
            });
        }
    });
    (url, count)
}

/// Calls one after the other, on whatever worker, share one connection.
#[test]
fn held_calls_in_a_row_make_one_connection() {
    let (url, count) = keep_alive();
    let src = format!(
        "import std.request\nfor _ in 0..50 {{ request.get(\"{url}\").unwrap() }}\nfor _ in 0..50 {{\n    parallel {{ spawn {{ request.get(\"{url}\").unwrap() }} }}\n}}\nprint(\"done\")\n"
    );
    assert_eq!(stdout("keep", &src), "done\n");
    assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);
}
