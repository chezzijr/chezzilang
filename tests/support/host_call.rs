//! `host_call(secs)`, a Chezzi call that no halt can cut while it runs: a read of a FIFO by
//! `fs.read_file` (`Kind::Blocking`), whose writer comes after `secs`. The program imports `std.fs` and
//! `std.process`. The writer gives up after 20 s when nobody reads.

pub const HOST_CALL: &str = r#"
fn host_call(secs: str) {
    r := process.run("d=$(mktemp -d); mkfifo $d/f; echo $d/f; (timeout 20 sh -c 'sleep {secs}; echo x > '$d/f; rm -r $d) >/dev/null 2>&1 &").unwrap()
    _ := fs.read_file(r.stdout.decode().unwrap().trim())
}
"#;
