//! The limit on open files: a program gets the hard limit, and a child of it the limit
//! that the program was started with, as in Go. A child that uses `select` breaks on an fd above 1023.
#![cfg(target_os = "linux")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::process::CommandExt;
use std::process::Command;

#[path = "support/tmp_dir.rs"]
mod tmp_dir;

use tmp_dir::TmpDir;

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
test fn t() { main() }
main()
"#;

/// `chezzi <how> <file>` with a soft limit of `soft`: what it printed.
fn chezzi(how: &str, soft: libc::rlim_t, src: &str) -> String {
    let dir = TmpDir::new();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_chezzi"));
    cmd.arg(how).arg(dir.write("limit_test.chz", src));
    // SAFETY: `getrlimit` and `setrlimit` are system calls that take no lock.
    unsafe {
        cmd.pre_exec(move || {
            let mut lim = std::mem::zeroed();
            libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim);
            lim.rlim_cur = soft;
            libc::setrlimit(libc::RLIMIT_NOFILE, &lim);
            Ok(())
        })
    };
    let out = cmd.output().unwrap();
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
