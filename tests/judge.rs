//! Gate over the `judge/` known-answer oracle: `judge/run.chz` must type-check against the
//! current `std.fs` surface, or the oracle silently bit-rots with nothing to notice.

use std::process::Command;

use crate::support::tmp_dir::TmpDir;

#[test]
fn judge_run_type_checks() {
    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .args(["check", "judge/run.chz"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("run chezzi check judge/run.chz");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "judge/run.chz failed to type-check:\n{stderr}"
    );
}

use std::path::PathBuf;

/// Every committed `judge/problems/<slug>/samples/*.in`, counted at check time. A literal
/// here would break the moment a problem is added, and would not notice a harness that
/// silently globbed nothing.
fn committed_sample_count() -> usize {
    let probs = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("judge/problems");
    let mut n = 0;
    for entry in std::fs::read_dir(&probs).expect("read judge/problems") {
        let samples = entry.expect("judge/problems entry").path().join("samples");
        if let Ok(rd) = std::fs::read_dir(&samples) {
            n += rd
                .filter_map(|f| f.ok())
                .filter(|f| f.path().extension().map(|x| x == "in").unwrap_or(false))
                .count();
        }
    }
    n
}

/// Run the just-built binary against the harness, pointing the harness at that same binary.
fn judge(args: &[&str]) -> (bool, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .args(args)
        .env("CHEZZI_BIN", env!("CARGO_BIN_EXE_chezzi"))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .unwrap_or_else(|e| panic!("run chezzi {args:?}: {e}"));
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// `chezzi check` writes diagnostics to stderr and `ok: no type errors` to stdout, so an
/// empty stderr is the whole warning channel. This goes red on its own if the discarded
/// `Option` at `judge/run.chz:50` is left unbound: the check then exits 0 and still warns.
#[test]
fn judge_run_check_is_warning_free() {
    let (_, _, stderr) = judge(&["check", "judge/run.chz"]);
    assert!(
        stderr.is_empty(),
        "chezzi check judge/run.chz is not silent:\n{stderr}"
    );
}

/// The committed samples must actually RUN, not merely type-check: this exercises the glob,
/// the `list_dir` slug scan, the subprocess and the verdict logic. `--samples-only` reads only
/// the committed `judge/problems/*/samples`, so it needs no network and no g++.
#[test]
fn judge_samples_pass() {
    let n = committed_sample_count();
    assert!(
        n > 0,
        "no committed samples under judge/problems/*/samples/"
    );
    let (ok, stdout, stderr) = judge(&["run", "judge/run.chz", "--samples-only"]);
    assert!(ok, "judge harness exited non-zero:\n{stdout}\n{stderr}");
    assert!(
        stdout.contains(&format!(
            "done: {n} case(s), 0 failure(s), 0 problem(s) skipped"
        )),
        "expected {n} committed sample case(s), all passing:\n{stdout}\n{stderr}"
    );
}

/// The harness must test the binary cargo just built. With another `CARGO_TARGET_DIR` its default
/// `./target/release/chezzi` is a stale, unrelated binary - and in a fresh worktree it is
/// absent entirely. A non-zero exit and the string `exit 127` are therefore
/// facts BOTH branches produce, so neither can falsify this. The falsifying evidence is a
/// MARKER that only the stand-in binary prints: `judge_case` builds its FAULT detail as
/// `exit {r.code}: {first_line(r.stderr)}` and `main` prints that detail to stdout. A missing
/// binary cannot be the evidence: not every `timeout` names the path it failed to run (the one of
/// Ubuntu 26.04 does not).
#[test]
fn judge_harness_honours_chezzi_bin() {
    let dir = TmpDir::new();
    let stand_in = dir.write("stand_in.sh", "echo stand-in-ran >&2\nexit 3\n");
    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .args(["run", "judge/run.chz", "--samples-only", "weird_algorithm"])
        .env("CHEZZI_BIN", format!("sh {}", stand_in.display()))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("run chezzi run judge/run.chz");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        !out.status.success() && stdout.contains("exit 3: stand-in-ran"),
        "CHEZZI_BIN was ignored - the harness ran some other binary:\n{stdout}"
    );
}

/// The full sweep: the committed samples plus every `judge/lc/<problem>` solution against its
/// Library Checker cases and checker. Off the default `cargo test` path: the first run clones the
/// pinned Library Checker commit into `judge/vendor/` and builds the cases with g++. Run
/// `cargo test --release --test guards judge -- --ignored`.
#[test]
#[ignore]
fn judge_full_sweep_heavy() {
    let (ok, stdout, stderr) = judge(&["run", "judge/run.chz", "--timeout", "30"]);
    assert!(
        ok && stdout.contains("0 failure(s), 0 problem(s) skipped"),
        "full judge sweep did not pass clean:\n{stdout}\n{stderr}"
    );
}
