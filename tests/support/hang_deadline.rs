//! A subprocess `chezzi run` that may hang (TICKET-118): a bounded "did it exit" answer, as an
//! `Output`. The wait itself is `end_within` in `child_end.rs`.

use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;

#[path = "child_end.rs"]
pub mod child_end;

use child_end::output_within;

/// Run `chezzi run <program>`, optionally forcing `CHEZZI_THREADS=<threads>` (env removed when
/// `None`), for up to 10s; `None` means the child was killed for outliving that.
pub fn run_with_hang_deadline(program: &Path, threads: Option<&str>) -> Option<Output> {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_chezzi"));
    cmd.args(["run", program.to_str().unwrap()]);
    match threads {
        Some(t) => {
            cmd.env("CHEZZI_THREADS", t);
        }
        None => {
            cmd.env_remove("CHEZZI_THREADS");
        }
    }
    let child = cmd
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn chezzi");
    output_within(child, Duration::from_secs(10))
}
