//! The limit on open files: a program gets the hard limit, and a child of it the limit
//! that the program was started with, as in Go. A child that uses `select` breaks on an fd above 1023.
#![cfg(target_os = "linux")]

use std::io::{BufRead, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};

use crate::support::tmp_dir::TmpDir;

/// A child gets the old limit a moment after its start, so it waits for that.
const SRC: &str = r#"import std.io
import std.process
OLD := "until [ $(ulimit -Sn) = 100 ]; do :; done; echo 100"
fn main() {
    held := [io.open("/dev/null").unwrap() for _ in 0..200]
    print(held.len())
    print(process.run(OLD).unwrap().stdout.decode().unwrap().trim())
    c := process.spawn_child("sh", ["-c", OLD]).unwrap()
    print(c.stdout().read_all().unwrap().decode().unwrap().trim())
    c.wait_child().unwrap()
    process.call("sh", ["-c", OLD]).unwrap()
}
test "t" { main() }
main()
"#;

/// `chezzi <how> <file>` with a soft limit of `soft`, and a hard one of `hard` when it is given.
fn command(
    dir: &TmpDir,
    how: &str,
    soft: libc::rlim_t,
    hard: Option<libc::rlim_t>,
    src: &str,
) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_chezzi"));
    cmd.arg(how).arg(dir.write("limit_test.chz", src));
    // SAFETY: `getrlimit` and `setrlimit` are system calls that take no lock.
    unsafe {
        cmd.pre_exec(move || {
            let mut lim = std::mem::zeroed();
            libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim);
            lim.rlim_cur = soft;
            lim.rlim_max = hard.unwrap_or(lim.rlim_max);
            libc::setrlimit(libc::RLIMIT_NOFILE, &lim);
            Ok(())
        })
    };
    cmd
}

/// What `chezzi <how> <file>` printed, with a soft limit of `soft`.
fn chezzi(how: &str, soft: libc::rlim_t, src: &str) -> String {
    let dir = TmpDir::new();
    let out = command(&dir, how, soft, None, src).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{how}: {text}");
    text.into_owned()
}

#[test]
fn a_program_gets_the_hard_limit_and_its_child_the_old_one() {
    assert_eq!(chezzi("run", 100, SRC), "200\n100\n100\n100\n");
    chezzi("test", 100, SRC);
}

/// Every request holds its fds when the first one ends: the server answers after the last has come.
#[test]
fn a_burst_of_requests_does_not_reach_the_old_limit() {
    const N: usize = 200;
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", l.local_addr().unwrap());
    std::thread::spawn(move || {
        let all: Vec<_> = l.incoming().take(N).map(|s| s.unwrap()).collect();
        for mut s in all {
            let _ = s.read(&mut [0; 4096]);
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
        }
    });
    let src = format!(
        "import std.request\nparallel {{\n    for _ in 0..{N} {{\n        spawn {{\n            match request.get(\"{url}\", timeout_ms=20000) {{\n                ?_ {{}}\n                !e {{ print(e.error()) }}\n            }}\n        }}\n    }}\n}}\n"
    );
    assert_eq!(chezzi("run", 256, &src), "");
}

/// Idle clients hold more fds than the server may open: it closes the oldest one for each new client.
#[test]
fn an_http_server_without_a_free_fd_drops_idle_connections() {
    const SERVER: &str = "import std.http\nimport std.io\nimport std.net\nl := net.listen(\"127.0.0.1:0\").unwrap()\nprint(l.addr().unwrap())\nio.stdout().flush().unwrap()\nprint(http.serve(l, fn (q: http.Request) -> http.Response: http.text(200, \"ok\")))\n";
    let dir = TmpDir::new();
    let mut child = command(&dir, "run", 40, Some(40), SERVER)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut out = std::io::BufReader::new(child.stdout.take().unwrap());
    let mut addr = String::new();
    out.read_line(&mut addr).unwrap();
    let mut open = Vec::new();
    let answers: Vec<String> = (0..80)
        .map(|_| {
            let Ok(mut s) = TcpStream::connect(addr.trim()) else {
                return "no connection".to_string();
            };
            s.set_read_timeout(Some(std::time::Duration::from_secs(20)))
                .unwrap();
            s.write_all(b"GET / HTTP/1.1\r\n\r\n").unwrap();
            let mut got = Vec::new();
            let mut some = [0; 4096];
            while !got.ends_with(b"ok") {
                match s.read(&mut some) {
                    Ok(n) if n > 0 => got.extend_from_slice(&some[..n]),
                    end => return format!("{end:?}"),
                }
            }
            open.push(s);
            "ok".to_string()
        })
        .collect();
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(answers, vec!["ok"; 80]);
}
