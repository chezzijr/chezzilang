//! `chezzi test` — the Rust-side test runner (M20).
//!
//! Discovers `*_test.chz` files, compiles each as its own entry graph, and invokes every `test fn`
//! (free tests + suite methods) on a reusable VM. The runner is Rust-side by necessity: a Chezzi
//! `recover` only hands back the fault *message*, not its `span`, so only Rust catching the
//! `RuntimeError` directly gets the `.span` (hence `file:line`) the headline feature needs.
//!
//! This orchestration's output is Rust-formatted `PASS/FAIL`, not Chezzi program stdout, so no
//! golden-output gate applies.

use crate::base::op::Program;
use crate::vm::{FaultSource, Vm};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The outcome of a `chezzi test` run: the rendered report and whether everything passed.
pub struct TestReport {
    /// The lossy render — what every string-matching consumer reads. Byte-identical to the
    /// pre-change report for any UTF-8 capture, EXCEPT a captured `"\r\n"`: the render loop moved
    /// from `str::lines()` (which strips a trailing `\r`) to `split_inclusive(|&b| b == b'\n')`, so
    /// `"a\r\n"` now renders `    a\r\n` where it used to render `    a\n` — the `\r` is the
    /// program's real byte.
    pub text: String,
    // ponytail: a second copy of `bytes`; make it a `Cow` accessor if a report ever gets large.
    /// The byte-exact report the CLI writes to fd 1 (`--show-output` can carry non-UTF-8).
    pub bytes: Vec<u8>,
    /// A failing test's captured stderr (`io.eprint`), under `--show-output` — never mixed into
    /// `bytes`/`text`, since that would change every string-matching consumer of the stdout report.
    pub stderr_bytes: Vec<u8>,
    pub passed: bool,
}

/// Report verbosity for the CLI ergonomics wave. `Normal` is the DEFAULT and its output is
/// byte-identical to the pre-wave runner (the load-bearing invariant the golden-output gate compares).
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Verbosity {
    /// One `PASS/FAIL/ERROR name (file[:line])` line per test, then the summary (today's output).
    #[default]
    Normal,
    /// One char per test (`.`/`F`/`E`/`M`/`T`/`S`/`C`) then the summary line — no per-test lines.
    Quiet,
    /// `Normal` plus per-test wall-clock timing (`… (Nms)`) and a total-duration summary line.
    Verbose,
}

/// Opt-in knobs for a `chezzi test` run. `Default` = every feature OFF, `Verbosity::Normal`,
/// `color` off — the exact pre-wave behavior, so the render path a default run takes is unchanged
/// and the `chz_suite_passes` regression gate stays green. Each new flag is gated on
/// its field being non-default (mirroring the off-by-default `--max-heap`/`--timeout` summary clauses).
#[derive(Clone, Default)]
pub struct RunOpts {
    /// `--max-heap` per-test live-heap cap in bytes (`0` = OFF).
    pub max_heap: usize,
    /// `--timeout` per-test wall-clock cap in ms (`0` = OFF).
    pub timeout_ms: u64,
    /// `-k`/`--filter` substring: run only tests whose displayed name contains it (`None` = all).
    pub filter: Option<String>,
    /// `--fail-fast`: stop after the first non-pass verdict (in deterministic declaration order).
    pub fail_fast: bool,
    /// `--show-output`: also show a passing test's captured output ([`kept_output`]).
    pub show_output: bool,
    /// `--errors=json`: emit ONLY a JSON document (per-test results + totals), no human lines.
    pub json: bool,
    /// `-q`/`-v` verbosity.
    pub verbosity: Verbosity,
    /// Colorize the verdict tag (resolved to a bool in `cmd_test` via `IsTerminal`; the runner never
    /// probes the tty itself so a captured (non-tty) test harness never sees ANSI unless forced).
    pub color: bool,
}

/// A fault's rendered position + call trace, shared by the `Fail`/`Error` verdicts.
///
/// `pos` is the `path:line:col` string [`crate::lexer::render_span`] produces — identical to what
/// `chezzi run` prints. `line` is kept ONLY so `--errors=json`'s `line` key stays byte-unchanged
/// (that document deliberately carries no `col`). `frames` holds the [`crate::vm::format_frames`]
/// entries whose call span carries a real module coordinate; it is EMPTY when the fault was in the
/// test body itself — the sole frame there is the invoke frame `Vm::invoke_test` pushes with
/// `Span::RUNTIME`, which `fault_site` drops (`## Digest` gotcha 9).
#[derive(Clone)]
struct FaultSite {
    pos: String,
    line: usize,
    frames: Vec<String>,
    /// A deadlock verdict's blocked tasks ([`crate::vm::deadlock::listing`]): `frames` then holds
    /// their rendered listing, and `--errors=json` lists them as `tasks`. Empty for any other fault.
    tasks: Vec<crate::vm::deadlock::BlockedTask>,
    /// `tasks` as `--errors=json`'s `tasks` array ([`tasks_json`]); empty when there are none.
    tasks_json: String,
}

/// A deadlock listing as the `--errors=json` `tasks` array: each blocked task's `wait`, its site
/// (`file`, `line`, `col`) and its `frames` (`function` and the call site), innermost first. A span
/// with no module coordinate carries no `file`.
fn tasks_json(tasks: &[crate::vm::deadlock::BlockedTask], files: &[(u32, PathBuf)]) -> String {
    let site = |span: crate::ast::Span| {
        let file = files
            .iter()
            .find(|(f, _)| *f == span.source_file())
            .map(|(_, p)| crate::lexer::display_path(p).to_string_lossy().into_owned());
        let mut s = String::new();
        if let Some(file) = file {
            s.push_str(&format!("\"file\":{},", json_string(&file)));
        }
        s.push_str(&format!("\"line\":{},\"col\":{}", span.line, span.col));
        s
    };
    let mut s = String::from("[");
    for (i, t) in tasks.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push_str(&format!(
            "{{\"wait\":{},{},\"frames\":[",
            json_string(&t.wait),
            site(t.span)
        ));
        for (j, f) in t.frames.iter().enumerate() {
            if j > 0 {
                s.push(',');
            }
            s.push_str(&format!(
                "{{\"function\":{},{}}}",
                json_string(&f.function),
                site(f.span)
            ));
        }
        s.push_str("]}");
    }
    s.push(']');
    s
}

/// One test's verdict. `assert` is the ONE intended failure signal of a (void) `test fn`, so an
/// `assert` fault is a `Fail`; any OTHER runtime fault (OOB, div-by-zero, missing key, native fault,
/// a crashed setup hook) is an unexpected `Error` — the pytest FAILED-vs-ERROR distinction.
///
/// Extension point for the ergonomics wave: new buckets (`TimedOut`, `OverMemory`, …) become new
/// variants here; the render loop + summary + `passed` flag fan out from a single `match`.
#[derive(Clone)]
enum Verdict {
    Pass,
    Fail {
        site: FaultSite,
        msg: String,
    },
    Error {
        site: FaultSite,
        msg: String,
    },
    /// `chezzi test --max-heap` — the test's live heap exceeded the cap and it was hard-aborted. No
    /// meaningful source line (the abort fires at a GC boundary, not a statement). Counts as failure.
    OverMemory {
        msg: String,
        /// A deadlock in the abort's `defer`s: the blocked tasks' listing; else empty.
        frames: Vec<String>,
    },
    /// `chezzi test --timeout` — the test ran longer than the wall-clock cap and was hard-aborted at a
    /// loop back-edge. No meaningful source line (the abort fires at a checkpoint, not a statement).
    /// Counts as failure.
    TimedOut {
        msg: String,
    },
    /// `std.testing.skip` ended the test. Not a failure.
    Skip {
        reason: String,
    },
    /// A nested test that the end of the test around it, or `--fail-fast`, cut. Counts as failure.
    Cancelled {
        why: &'static str,
    },
    /// The test's own body and cleanups passed, but not every test nested in it did.
    NestedFailed {
        msg: String,
    },
}

impl Verdict {
    /// Does the run stay green? `--fail-fast` and a test's verdict over its nested ones ask too.
    fn is_ok(&self) -> bool {
        match self {
            Verdict::Pass | Verdict::Skip { .. } => true,
            Verdict::Fail { .. }
            | Verdict::Error { .. }
            | Verdict::OverMemory { .. }
            | Verdict::TimedOut { .. }
            | Verdict::Cancelled { .. }
            | Verdict::NestedFailed { .. } => false,
        }
    }
}

/// One test's result (for the report + summary counts).
struct Outcome {
    /// The test's name (`fn_name` for a free test, `Suite::method` for a suite test, the joined
    /// name for a nested one).
    name: String,
    /// A nested test's own name and how deep it is nested: its row shows the name alone, indented.
    nested: Option<(String, usize)>,
    /// The `*_test.chz` file the test came from (the `file` half of `file:line`).
    file: String,
    /// Pass / Fail (assert) / Error (any other fault): the row's first fault ([`RowFaults`]).
    verdict: Verdict,
    /// Every later fault of the row, first to last: an `  also` line each.
    also: Vec<Verdict>,
    /// Wall-clock time the invoke took (always measured — negligible; surfaced only under `-v`/json).
    duration: Duration,
    /// The test's captured stdout, as [`kept_output`] keeps it (else empty).
    captured_out: Vec<u8>,
    /// The test's captured stderr (`io.eprint`), as [`kept_output`] keeps it (else empty).
    captured_err: Vec<u8>,
}

/// The JSON status token for a verdict (mirrors `--errors=json` on `check`/`run` for CI consumers).
fn verdict_status(v: &Verdict) -> &'static str {
    match v {
        Verdict::Pass => "pass",
        Verdict::Fail { .. } => "fail",
        Verdict::Error { .. } => "error",
        Verdict::OverMemory { .. } => "over_memory",
        Verdict::TimedOut { .. } => "timed_out",
        Verdict::Skip { .. } => "skipped",
        Verdict::Cancelled { .. } => "cancelled",
        Verdict::NestedFailed { .. } => "fail",
    }
}

/// The source line for a verdict, if it has a meaningful one (Fail/Error only).
fn verdict_line(v: &Verdict) -> Option<usize> {
    match v {
        Verdict::Fail { site, .. } | Verdict::Error { site, .. } => Some(site.line),
        Verdict::Pass
        | Verdict::OverMemory { .. }
        | Verdict::TimedOut { .. }
        | Verdict::Skip { .. }
        | Verdict::Cancelled { .. }
        | Verdict::NestedFailed { .. } => None,
    }
}

/// The text of a verdict: why the test failed, or why it was skipped. `None` for a `Pass`.
fn verdict_msg(v: &Verdict) -> Option<&str> {
    match v {
        Verdict::Pass => None,
        Verdict::Fail { msg, .. }
        | Verdict::Error { msg, .. }
        | Verdict::OverMemory { msg, .. }
        | Verdict::TimedOut { msg }
        | Verdict::NestedFailed { msg }
        | Verdict::Skip { reason: msg } => Some(msg),
        Verdict::Cancelled { why } => Some(why),
    }
}

/// Wrap `s` in an ANSI color when `color` is on, else return it untouched. `code`: 32 green, 31 red,
/// 33 yellow. Only ever called with `color == true` from a resolved-tty CLI, so a captured test
/// harness (color defaults false) never emits an escape.
fn paint(s: &str, code: u8, color: bool) -> String {
    if color {
        format!("\x1b[{code}m{s}\x1b[0m")
    } else {
        s.to_string()
    }
}

/// Encode a string as a JSON string literal (minimal, zero-dep). Dup of `main.rs::json_string` — that
/// one lives in the bin crate, unreachable from this lib module; the escaper is ~12 lines, not worth a
/// shared crate seam.
fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Resolve a caught fault's position + call trace: the fault's own `trace`, which the VM handed
/// over with it ([`crate::vm::Sourced`]). A deadlock verdict's fault reports the run's listing
/// ([`Vm::take_listing`]), sited at its first task; the listing is taken either way, so the next
/// test starts with none. Called before the next invoke, whose reset drops the verdict.
///
/// `fallback` preserves the pre-fix behaviour of naming the test file when the fault's own span
/// carries no module coordinate (`Span::file == 0`, e.g. a synthesized span) — see `## Decisions`.
///
/// The captured trace always carries the invoke frame `Vm::invoke_test` (or
/// `invoke_suite_method`/`build_suite_instance`) pushed with `Span::RUNTIME`, `file: 0`. That frame
/// is dropped here (filtering on `span.file != 0`), NOT in `vm::format_frames`, because
/// `chezzi run`'s trace never carries one and moving the rule into the shared renderer would change
/// `chezzi run`'s output too.
fn traced_fault_site(
    vm: &Vm,
    e: &crate::vm::RuntimeError,
    trace: Vec<crate::vm::TraceFrame>,
    files: &[(u32, PathBuf)],
    fallback: &Path,
) -> FaultSite {
    let trace: Vec<crate::vm::TraceFrame> =
        trace.into_iter().filter(|f| f.span.file != 0).collect();
    let listed = vm.take_listing();
    let tasks = if vm.deadlocked() { listed } else { Vec::new() };
    let tasks: Vec<crate::vm::deadlock::BlockedTask> = tasks
        .into_iter()
        .map(|mut t| {
            t.frames.retain(|f| f.span.file != 0);
            t
        })
        .collect();
    let span = tasks.first().map_or(e.span, |t| t.span);
    let path = files
        .iter()
        .find(|(f, _)| *f == span.source_file())
        .map(|(_, p)| p.as_path())
        .unwrap_or(fallback);
    FaultSite {
        pos: crate::lexer::render_span(span, Some(path)),
        line: span.line as usize,
        frames: if tasks.is_empty() {
            crate::vm::format_frames(&trace, files)
        } else {
            crate::vm::deadlock::render(&tasks, files)
        },
        tasks_json: if tasks.is_empty() {
            String::new()
        } else {
            tasks_json(&tasks, files)
        },
        tasks,
    }
}

/// Bucket a caught per-test `RuntimeError`. The `is_over_memory` marker takes priority: a `--max-heap`
/// hard-abort is `OverMemory` regardless of what fault emerged from the unwind (a defer may fault while
/// unwinding — the abort re-stamps the marker onto whatever propagates, and it crosses the worker→
/// parent boundary WITH the error, so a spawned task's runaway aborts on either engine). Else an
/// `assert` failure → `Fail`, anything else → `Error`.
fn verdict_from_fault(mut e: crate::vm::RuntimeError, site: FaultSite) -> Verdict {
    if !site.tasks.is_empty() {
        e.message = crate::vm::deadlock::header();
    }
    // `is_timed_out` checked FIRST. It is mutually exclusive with `is_over_memory` in practice (a
    // timeout trips at a loop back-edge, over-memory at a GC boundary — a single abort carries one
    // marker), so the order only fixes a nominal tie; either way the abort buckets, never FAIL/ERROR.
    if e.is_skip {
        Verdict::Skip { reason: e.message }
    } else if e.is_timed_out {
        Verdict::TimedOut { msg: e.message }
    } else if e.is_over_memory {
        let frames = if site.tasks.is_empty() {
            Vec::new()
        } else {
            site.frames
        };
        Verdict::OverMemory {
            msg: e.message,
            frames,
        }
    } else if e.is_assert {
        Verdict::Fail {
            site,
            msg: e.message,
        }
    } else {
        Verdict::Error {
            site,
            msg: e.message,
        }
    }
}

/// Post-hoc `--timeout` honesty check, applied to the measured wall clock AFTER the invoke returns.
/// The deadline abort fires at a VM checkpoint, and a `Kind::Blocking` native (every `std.fs` and
/// whole-file `std.io` syscall) is offloaded to the dirty pool with no checkpoint
/// until it returns — so a test that spends its life inside one runs to completion and lands `Pass`
/// having blown the cap by any margin. We cannot interrupt it, but reporting PASS on it teaches
/// distrust of every green run, so it buckets `TimedOut` here instead. The message deliberately
/// differs from the abort path's `test exceeded --timeout (Nms)` so a report distinguishes "cut
/// short" from "overran, uninterruptible".
///
/// **Only `Pass` is upgraded.** A `Fail`/`Error`/`OverMemory`/already-`TimedOut` verdict keeps its own
/// bucket: an assertion failure says more about the test than "also slow" does.
fn apply_timeout_overrun(verdict: Verdict, duration: Duration, opts: &RunOpts) -> Verdict {
    if opts.timeout_ms > 0
        && matches!(verdict, Verdict::Pass)
        && duration.as_millis() > u128::from(opts.timeout_ms)
    {
        return Verdict::TimedOut {
            msg: format!(
                "test exceeded --timeout ({}ms): ran {}ms and could not be aborted (a blocking \
                 std.fs or whole-file std.io call has no checkpoint until it returns)",
                opts.timeout_ms,
                duration.as_millis()
            ),
        };
    }
    verdict
}

/// Run every `test fn` discovered under `root` (a single `*_test.chz` file or a directory walked
/// recursively). Returns the rendered report + overall pass/fail. Never panics on a test fault — the
/// VM stays reusable, so one failing test does not abort the rest.
pub fn run_tests(root: &Path) -> TestReport {
    run_tests_opts(root, RunOpts::default())
}

/// Like [`run_tests`], plus the opt-in `--max-heap` per-test cap (`max_heap`: byte count, `0` = OFF).
pub fn run_tests_capped(root: &Path, max_heap: usize) -> TestReport {
    run_tests_opts(
        root,
        RunOpts {
            max_heap,
            ..Default::default()
        },
    )
}

/// Like [`run_tests_capped`], plus the opt-in `--timeout` per-test wall-clock cap (`timeout_ms`: ms,
/// `0` = OFF).
pub fn run_tests_timed(root: &Path, max_heap: usize, timeout_ms: u64) -> TestReport {
    run_tests_opts(
        root,
        RunOpts {
            max_heap,
            timeout_ms,
            ..Default::default()
        },
    )
}

/// The core runner. `opts` carries every opt-in
/// ergonomics knob. **`RunOpts::default()` reproduces the pre-wave output byte-for-byte** — every new
/// clause is gated on its field being non-default, so the render path a no-flag run takes is unchanged
/// and the `chz_suite_passes` regression gate stays green.
///
/// **Determinism / ordering:** files run in sorted path order; within a file, free tests run in
/// declaration order, then each suite's methods in declaration order. `--fail-fast` stops at the first
/// non-pass in exactly that order (later tests simply don't run).
pub fn run_tests_opts(root: &Path, opts: RunOpts) -> TestReport {
    let files = match collect_test_files(root) {
        Ok(f) => f,
        Err(e) => {
            let text = format!("chezzi test: {e}\n");
            return TestReport {
                bytes: text.clone().into_bytes(),
                text,
                stderr_bytes: Vec::new(),
                passed: false,
            };
        }
    };
    if files.is_empty() {
        let text = format!("no *_test.chz files found under {}\n", root.display());
        return TestReport {
            bytes: text.clone().into_bytes(),
            text,
            stderr_bytes: Vec::new(),
            passed: false,
        };
    }

    let mut outcomes: Vec<Outcome> = Vec::new();
    // A compile/type/resolve error fails a whole file before any test runs. Collected (not rendered
    // inline) so the JSON path can suppress the human `ERROR <file>` lines.
    let mut file_error_msgs: Vec<(String, FileError)> = Vec::new();
    // Tests skipped by `--filter` (threaded up from the invoke sites — discovery of names happens
    // inside the compiled program, not before).
    let mut filtered_out = 0usize;
    // Tests a file daemon's fault stopped before they started (`not_run`).
    let mut not_run = 0usize;
    // One `chezzi test` invocation prints each distinct checker warning ONCE — see `run_file`.
    let mut seen_warnings: std::collections::HashSet<String> = std::collections::HashSet::new();

    for file in &files {
        match run_file(file, &opts, &mut seen_warnings) {
            Ok((mut file_outcomes, skipped, stopped)) => {
                filtered_out += skipped;
                not_run += stopped;
                let hit_non_pass = file_outcomes.iter().any(|o| !o.verdict.is_ok());
                outcomes.append(&mut file_outcomes);
                // `--fail-fast`: after a file that produced a non-pass, don't start the next file.
                if opts.fail_fast && hit_non_pass {
                    break;
                }
            }
            Err(fe) => {
                file_error_msgs.push((file.display().to_string(), *fe));
                if opts.fail_fast {
                    break;
                }
            }
        }
    }

    let file_errors = file_error_msgs.len();
    let total = outcomes.len();
    let failed = outcomes
        .iter()
        .filter(|o| {
            matches!(
                o.verdict,
                Verdict::Fail { .. } | Verdict::NestedFailed { .. }
            )
        })
        .count();
    let errored = outcomes
        .iter()
        .filter(|o| matches!(o.verdict, Verdict::Error { .. }))
        .count();
    let over_memory = outcomes
        .iter()
        .filter(|o| matches!(o.verdict, Verdict::OverMemory { .. }))
        .count();
    let timed_out = outcomes
        .iter()
        .filter(|o| matches!(o.verdict, Verdict::TimedOut { .. }))
        .count();
    let skipped = outcomes
        .iter()
        .filter(|o| matches!(o.verdict, Verdict::Skip { .. }))
        .count();
    let cancelled = outcomes
        .iter()
        .filter(|o| matches!(o.verdict, Verdict::Cancelled { .. }))
        .count();
    let passed_count = total - failed - errored - over_memory - timed_out - skipped - cancelled;
    // A filter that matches nothing is NOT a silent "0 tests" — call it out and fail deterministically
    // (mirrors the zero-discovered rule). Only when the filter is what emptied the run.
    let filter_no_match = opts.filter.is_some() && total == 0 && file_errors == 0;
    let no_tests_discovered = opts.filter.is_none() && total == 0 && file_errors == 0;
    let passed = failed == 0
        && errored == 0
        && over_memory == 0
        && timed_out == 0
        && cancelled == 0
        && file_errors == 0
        && not_run == 0
        && !no_tests_discovered
        && !filter_no_match;

    // --- JSON machine output: emit ONLY the document, no human lines (like `check --errors=json`). ---
    if opts.json {
        let text = render_json(
            &outcomes,
            &file_error_msgs,
            total,
            passed_count,
            failed,
            errored,
            over_memory,
            timed_out,
            skipped,
            cancelled,
            filtered_out,
            not_run,
        );
        return TestReport {
            bytes: text.clone().into_bytes(),
            text,
            stderr_bytes: Vec::new(),
            passed,
        };
    }

    let mut report = Vec::new();
    // File-level errors first (unchanged position + shape).
    for (file, fe) in &file_error_msgs {
        report.extend_from_slice(format!("ERROR {file}\n  {}\n", fe.rendered).as_bytes());
        push_indented(&mut report, &fe.captured_out);
    }

    match opts.verbosity {
        Verbosity::Quiet => {
            // One char per test, then the summary line. No per-test lines.
            let mut dots = String::new();
            for o in &outcomes {
                let (ch, code) = match &o.verdict {
                    Verdict::Pass => ('.', 32),
                    Verdict::Fail { .. } => ('F', 31),
                    Verdict::Error { .. } => ('E', 31),
                    Verdict::OverMemory { .. } => ('M', 33),
                    Verdict::TimedOut { .. } => ('T', 33),
                    Verdict::Skip { .. } => ('S', 33),
                    Verdict::Cancelled { .. } => ('C', 33),
                    Verdict::NestedFailed { .. } => ('F', 31),
                };
                dots.push_str(&paint(&ch.to_string(), code, opts.color));
            }
            if !dots.is_empty() {
                report.extend_from_slice(dots.as_bytes());
                report.push(b'\n');
            }
        }
        Verbosity::Normal | Verbosity::Verbose => {
            for o in &outcomes {
                render_line(&mut report, o, &opts);
            }
        }
    }

    report.extend_from_slice(
        format!("\n{total} test(s): {passed_count} passed, {failed} failed, {errored} errored")
            .as_bytes(),
    );
    // Off-by-default clauses: each stays absent unless its feature fired, so the common output is
    // byte-identical to the pre-wave runner.
    if over_memory > 0 {
        report.extend_from_slice(format!(", {over_memory} over-memory").as_bytes());
    }
    if timed_out > 0 {
        report.extend_from_slice(format!(", {timed_out} timed out").as_bytes());
    }
    if skipped > 0 {
        report.extend_from_slice(format!(", {skipped} skipped").as_bytes());
    }
    if cancelled > 0 {
        report.extend_from_slice(format!(", {cancelled} cancelled").as_bytes());
    }
    if file_errors > 0 {
        report.extend_from_slice(format!(", {file_errors} file error(s)").as_bytes());
    }
    if not_run > 0 {
        report.extend_from_slice(format!(" ({not_run} not run: a file daemon faulted)").as_bytes());
    }
    if opts.filter.is_some() {
        report.extend_from_slice(format!(" ({filtered_out} filtered out)").as_bytes());
    }
    if no_tests_discovered {
        report.extend_from_slice(" — no tests discovered".as_bytes());
    }
    if filter_no_match {
        // Safe: filter is Some here.
        let pat = opts.filter.as_deref().unwrap_or("");
        report.extend_from_slice(format!(" — no tests matched '{pat}'").as_bytes());
    }
    // Total timing is `-v`-only (non-deterministic → never in default/quiet, which the gate compares).
    if opts.verbosity == Verbosity::Verbose {
        // A nested test's time is part of the test's around it.
        let total_ms: u128 = outcomes
            .iter()
            .filter(|o| o.nested.is_none())
            .map(|o| o.duration.as_millis())
            .sum();
        report.extend_from_slice(format!(" in {total_ms}ms").as_bytes());
    }
    report.push(b'\n');

    // The captured stderr the outcomes kept ([`kept_output`]): one block per test, appended to fd 2
    // (never mixed into `report`/`bytes`, which stay the stdout document). A failed module init's
    // stderr comes first, as its `ERROR <file>` line does.
    let mut stderr_bytes = Vec::new();
    for (file, fe) in &file_error_msgs {
        push_stderr_block(&mut stderr_bytes, "(module init)", file, &fe.captured_err);
    }
    for o in &outcomes {
        push_stderr_block(&mut stderr_bytes, &o.name, &o.file, &o.captured_err);
    }

    TestReport {
        text: String::from_utf8_lossy(&report).into_owned(),
        bytes: report,
        stderr_bytes,
        passed,
    }
}

/// Render one per-test line into `report` for `Normal`/`Verbose`. Colorizes the tag, appends `-v`
/// timing, and (when `--show-output`) the indented captured stdout under a non-pass line.
fn render_line(out: &mut Vec<u8>, o: &Outcome, opts: &RunOpts) {
    let report = &mut Vec::new();
    let (name, depth) = match &o.nested {
        Some((name, depth)) => (name, *depth),
        None => (&o.name, 0),
    };
    let (tag, tail) = verdict_head(&o.verdict, &o.file, opts.color);
    report.extend_from_slice(format!("{tag} {name} {tail}").as_bytes());
    if opts.verbosity == Verbosity::Verbose {
        report.extend_from_slice(format!(" ({}ms)", o.duration.as_millis()).as_bytes());
    }
    report.push(b'\n');
    push_frames(report, &o.verdict);
    // Each later fault of the row, under the verdict's frames: `  also <STATUS> (<site>) <msg>`.
    for v in &o.also {
        let (tag, tail) = verdict_head(v, &o.file, opts.color);
        report.extend_from_slice(format!("  also {tag} {tail}\n").as_bytes());
        push_frames(report, v);
    }
    // The captured stdout the outcome kept ([`kept_output`]), indented under its line.
    push_indented(report, &o.captured_out);
    for line in report.split_inclusive(|&b| b == b'\n') {
        out.extend_from_slice("  ".repeat(depth).as_bytes());
        out.extend_from_slice(line);
    }
}

/// A verdict's tag (painted when `color`) and the rest of its line: `(<site>) <msg>`, the site
/// being the test file for a verdict with no source line, and `(<file>)` alone for a `Pass`.
fn verdict_head(v: &Verdict, file: &str, color: bool) -> (String, String) {
    let msg = verdict_msg(v).unwrap_or_default();
    match v {
        Verdict::Pass => (paint("PASS", 32, color), format!("({file})")),
        Verdict::Fail { site, .. } => (paint("FAIL", 31, color), format!("({}) {msg}", site.pos)),
        Verdict::Error { site, .. } => (paint("ERROR", 31, color), format!("({}) {msg}", site.pos)),
        Verdict::OverMemory { .. } => (paint("OVER-MEMORY", 33, color), format!("({file}) {msg}")),
        Verdict::TimedOut { .. } => (paint("TIMED-OUT", 33, color), format!("({file}) {msg}")),
        Verdict::Skip { .. } => (paint("SKIP", 33, color), format!("({file}) {msg}")),
        Verdict::Cancelled { .. } => (paint("CANCELLED", 33, color), format!("({file}) {msg}")),
        Verdict::NestedFailed { .. } => (paint("FAIL", 31, color), format!("({file}) {msg}")),
    }
}

/// A verdict's frames (a fault's call trace, a deadlock's listing), one line each.
fn push_frames(report: &mut Vec<u8>, v: &Verdict) {
    let frames: &[String] = match v {
        Verdict::Fail { site, .. } | Verdict::Error { site, .. } => &site.frames,
        Verdict::OverMemory { frames, .. } => frames,
        Verdict::Pass
        | Verdict::TimedOut { .. }
        | Verdict::Skip { .. }
        | Verdict::Cancelled { .. }
        | Verdict::NestedFailed { .. } => &[],
    };
    for frame in frames {
        report.extend_from_slice(frame.as_bytes());
        report.push(b'\n');
    }
}

/// A row's captured stdout, each line indented 4 spaces under the row's line.
fn push_indented(report: &mut Vec<u8>, out: &[u8]) {
    for line in out.split_inclusive(|&b| b == b'\n') {
        report.extend_from_slice(b"    ");
        report.extend_from_slice(line);
        if line.last() != Some(&b'\n') {
            report.push(b'\n');
        }
    }
}

/// A row's captured stderr as one `--- captured stderr: <name> (<file>) ---` block; nothing when
/// it is empty.
fn push_stderr_block(stderr_bytes: &mut Vec<u8>, name: &str, file: &str, err: &[u8]) {
    if err.is_empty() {
        return;
    }
    stderr_bytes
        .extend_from_slice(format!("--- captured stderr: {name} ({file}) ---\n").as_bytes());
    stderr_bytes.extend_from_slice(err);
    if !err.ends_with(b"\n") {
        stderr_bytes.push(b'\n');
    }
}

/// Build the `--errors=json` document: `{"tests":[{name,file,line?,status,message?,tasks?,also?,duration_ms},…],"totals":{…}}` (`tasks`: a deadlock listing, [`tasks_json`]; `also`: the row's later faults, `[{line?,status,message,tasks?},…]`, only when there are any).
/// Diverges from `check`/`run`'s bare array (it needs `totals`), but reuses the flag name + the
/// suppress-all-human-output behavior for CLI consistency.
#[allow(clippy::too_many_arguments)]
/// One whole-file diagnostic (resolve/check/compile/init failure) that stopped a `*_test.chz` file
/// before any test ran. Carries both renderings: `rendered` for the human `ERROR <file>` line,
/// `message`/`file`/`line`/`col`/`help` for `--errors=json`'s `file_errors` array. `file`/`line`/`col`
/// are `None` when the failure has no module coordinate (never a claimed-wrong one — DEC-048).
/// `captured_out`/`captured_err`: what a failed module init printed (empty for every other failure).
struct FileError {
    rendered: String,
    message: String,
    file: Option<String>,
    line: Option<u32>,
    col: Option<u32>,
    help: Option<String>,
    captured_out: Vec<u8>,
    captured_err: Vec<u8>,
}

/// Build a [`FileError`] from the checker's first error. `path` is the module the error is anchored
/// in, when known.
fn file_error_from_check(e: &crate::checker::CheckError, path: Option<&Path>) -> FileError {
    FileError {
        rendered: e.render(path),
        message: e.message.clone(),
        file: path.map(|p| crate::lexer::display_path(p).to_string_lossy().into_owned()),
        line: Some(e.span.line),
        col: Some(e.span.col),
        help: e.help.clone(),
        captured_out: Vec::new(),
        captured_err: Vec::new(),
    }
}

#[allow(clippy::too_many_arguments)]
fn render_json(
    outcomes: &[Outcome],
    file_error_msgs: &[(String, FileError)],
    total: usize,
    passed: usize,
    failed: usize,
    errored: usize,
    over_memory: usize,
    timed_out: usize,
    skipped: usize,
    cancelled: usize,
    filtered_out: usize,
    not_run: usize,
) -> String {
    let mut s = String::from("{\"tests\":[");
    for (i, o) in outcomes.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push_str(&format!(
            "{{\"name\":{},\"file\":{},",
            json_string(&o.name),
            json_string(&o.file)
        ));
        push_verdict_json(&mut s, &o.verdict);
        if !o.also.is_empty() {
            s.push_str(",\"also\":[");
            for (j, v) in o.also.iter().enumerate() {
                if j > 0 {
                    s.push(',');
                }
                s.push('{');
                push_verdict_json(&mut s, v);
                s.push('}');
            }
            s.push(']');
        }
        s.push_str(&format!(",\"duration_ms\":{}}}", o.duration.as_millis()));
    }
    s.push_str("],\"file_errors\":[");
    for (i, (_, fe)) in file_error_msgs.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push('{');
        if let Some(file) = &fe.file {
            s.push_str(&format!("\"file\":{},", json_string(file)));
        }
        if let (Some(line), Some(col)) = (fe.line, fe.col) {
            s.push_str(&format!("\"line\":{line},\"col\":{col},"));
        }
        s.push_str(&format!(
            "\"severity\":\"error\",\"message\":{}",
            json_string(&fe.message)
        ));
        if let Some(help) = &fe.help {
            s.push_str(&format!(",\"help\":{}", json_string(help)));
        }
        s.push('}');
    }
    s.push_str("],\"totals\":{");
    s.push_str(&format!(
        "\"total\":{total},\"passed\":{passed},\"failed\":{failed},\"errored\":{errored},\
         \"over_memory\":{over_memory},\"timed_out\":{timed_out},\"skipped\":{skipped},\
         \"cancelled\":{cancelled},\"filtered_out\":{filtered_out},\
         \"not_run\":{not_run},\"file_errors\":{}}}}}\n",
        file_error_msgs.len()
    ));
    s
}

/// A verdict's `--errors=json` keys: `line?`, `status`, `message?`, `tasks?`.
fn push_verdict_json(s: &mut String, v: &Verdict) {
    if let Some(line) = verdict_line(v) {
        s.push_str(&format!("\"line\":{line},"));
    }
    s.push_str(&format!("\"status\":{}", json_string(verdict_status(v))));
    if let Some(msg) = verdict_msg(v) {
        s.push_str(&format!(",\"message\":{}", json_string(msg)));
    }
    if let Verdict::Error { site, .. } = v
        && !site.tasks_json.is_empty()
    {
        s.push_str(&format!(",\"tasks\":{}", site.tasks_json));
    }
}

/// Compile + run one `*_test.chz` file, returning a per-test outcome list (or a compile-error
/// message for the whole file). Compilation stays on the caller's thread; the run then dispatches on
/// a [`crate::vm::on_vm_stack`] thread — a cyclic-key `==` walks to `MAX_STRUCTURAL_DEPTH` = 10000
/// before faulting recoverably, which overflows the 8 MB main thread but not the 384 MB VM stack.
/// This matches `chezzi run` (which also runs on [`crate::run::run_file_with_entry`]'s VM-stack
/// thread), so a `test` verdict mirrors a `run`.
/// Returns `(per-test outcomes, count filtered out by `--filter`, count a file daemon's fault
/// stopped)` or a whole-file [`FileError`].
fn run_file(
    file: &Path,
    opts: &RunOpts,
    seen_warnings: &mut std::collections::HashSet<String>,
) -> Result<(Vec<Outcome>, usize, usize), Box<FileError>> {
    // A test file in a project sees the same dependencies `run` does; a standalone file keeps the
    // old single-root graph. `load` never fetches, so an unfetched dependency is a file error.
    let root = crate::resolver::find_root(file);
    let package_set = match crate::packages::load_project(&root) {
        Ok(set) => set,
        Err(msg) => {
            return Err(Box::new(FileError {
                rendered: msg.clone(),
                message: msg,
                file: Some(
                    crate::lexer::display_path(file)
                        .to_string_lossy()
                        .into_owned(),
                ),
                line: None,
                col: None,
                help: None,
                captured_out: Vec::new(),
                captured_err: Vec::new(),
            }));
        }
    };
    let build = crate::macro_expand::build_graph(file, None, Some(root), package_set);
    let graph = build.map_err(|e| FileError {
        rendered: e.to_string(),
        message: e.message.clone(),
        file: e
            .path
            .as_deref()
            .map(|p| crate::lexer::display_path(p).to_string_lossy().into_owned()),
        line: Some(e.span.line),
        col: Some(e.span.col),
        help: None,
        captured_out: Vec::new(),
        captured_err: Vec::new(),
    })?;
    let (res, warns) = crate::checker::check_graph_diags(&graph, None);
    // Advisory only — they go to stderr and change no test outcome, so a `--errors=json` run's
    // stdout stays the machine-readable result document.
    //
    // Deduplicated across the whole `chezzi test` invocation: every test file is its own entry
    // graph, so a warning in a SHARED imported module is re-checked (and would be re-printed) once
    // per importer. The key is the declaring module's path + span + message, not `Span::file` —
    // that id is a per-graph sequence and so differs between two files' graphs — and not the
    // rendered line alone, since two entry modules can collide on line/col/message.
    for w in &warns {
        let module = graph_path(&graph, w.span.file)
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        if seen_warnings.insert(format!("{module}|{w}")) {
            crate::errln!("{}", w.render(graph_path(&graph, w.span.file)));
        }
    }
    if let Err(errs) = res {
        // Surface the first type error (matches `chezzi check`'s headline).
        let first = errs
            .first()
            .map(|e| file_error_from_check(e, graph_path(&graph, e.span.file)));
        return Err(first
            .unwrap_or(FileError {
                rendered: "type error".into(),
                message: "type error".into(),
                file: None,
                line: None,
                col: None,
                help: None,
                captured_out: Vec::new(),
                captured_err: Vec::new(),
            })
            .into());
    }
    let program = crate::compiler::compile_graph(&graph).map_err(|e| {
        let path = graph_path(&graph, e.span.file);
        FileError {
            rendered: e.message.clone(),
            message: e.message.clone(),
            file: path.map(|p| crate::lexer::display_path(p).to_string_lossy().into_owned()),
            line: Some(e.span.line),
            col: Some(e.span.col),
            help: None,
            captured_out: Vec::new(),
            captured_err: Vec::new(),
        }
    })?;
    let program: Arc<Program> = Arc::new(program);
    let file_label = file.display().to_string();
    let opts = opts.clone();

    crate::vm::on_vm_stack(move || invoke_all(program, file_label, &opts))
}

/// The source path a `Span::file` id resolves to within `graph`'s module set — the same lookup the
/// warning dedupe key already performs, shared so `CheckError::render`'s two callers here don't
/// repeat the `find`.
fn graph_path(graph: &crate::resolver::ModuleGraph, file: u32) -> Option<&Path> {
    graph
        .modules
        .iter()
        .find(|m| m.file == file)
        .map(|m| m.id.0.as_path())
}

/// Run every `test fn` + suite in a compiled program on a fresh VM, returning per-test outcomes (or
/// an init-error message for the whole file). Ownership (not `&Arc`) so it can be moved onto its own
/// stack thread.
fn invoke_all(
    program: Arc<Program>,
    file_label: String,
    opts: &RunOpts,
) -> Result<(Vec<Outcome>, usize, usize), Box<FileError>> {
    let mut vm = Vm::for_program(Arc::clone(&program));
    let files = program.file_table();
    // `--max-heap` cap (0 = off). Per-test reset of the over-memory latch is VM-side (in each invoke
    // entry point), so `run_suite` needs no cap threading — the VM is already configured.
    vm.set_max_heap(opts.max_heap);
    // `--timeout` cap (0 = off). Like the heap cap it is VM config read at each invoke entry (which
    // arms a fresh deadline), so `run_suite` needs no threading — the VM is already configured.
    vm.set_timeout(opts.timeout_ms);
    let mut outcomes: Vec<Outcome> = Vec::new();
    let fallback = PathBuf::from(&file_label);
    // Initialize the module(s): run top-levels once so globals/functions/structs exist. A file
    // daemon's fault there names its source (an ownerless row, every test `not run`); any other
    // fault is the file's error.
    if let Err(faults) = vm.init_for_tests() {
        if faults[0].source == FaultSource::FileDaemon {
            let mut row = RowFaults::new();
            row.take(&mut vm, faults, Phase::Init, &files, &fallback);
            outcomes.push(row.ownerless(FaultSource::FileDaemon, &file_label));
        } else {
            return Err(init_error(&mut vm, &faults[0].err, &files));
        }
    }
    // Output no row owns yet (module top-level code, then a suite's setup): the first test row
    // that runs takes it ([`row_output`]), as pytest does.
    let mut carried = (Vec::new(), Vec::new());
    carry_output(&mut vm, &mut carried);

    let mut filtered_out = 0usize;
    // `--fail-fast` stopped the file: the tests it skips are not a file daemon's `not_run`.
    let mut fail_fast_stop = false;

    // Free tests, in declaration order.
    for (name, proto) in program.tests.iter() {
        if skips_test(&program, opts, name, *proto) {
            filtered_out += 1;
            continue;
        }
        if vm.file_ended() {
            break;
        }
        let start = Instant::now();
        vm.open_test(name, opts.filter.clone(), opts.fail_fast);
        // TICKET-200 — the invoke is ranked before the reap: the reap takes the slots it reads.
        let mut ran = vm.invoke_test(*proto).err().unwrap_or_default();
        let mut row = RowFaults::new();
        // A cleanup is an invoke: it drops the deadlock listing the body's sites read.
        if vm.owes_cleanup() {
            let body = std::mem::take(&mut ran);
            row.take(&mut vm, body, Phase::Body, &files, &fallback);
        }
        let cleaned = vm.run_cleanups();
        // Join this test's own daemons. The sites are read after the reap: a deadlock's listing
        // holds the reaped daemons too.
        let reaped = vm.reap_test_daemons();
        row.take(&mut vm, ran, Phase::Body, &files, &fallback);
        row.take(&mut vm, cleaned, Phase::Cleanup, &files, &fallback);
        row.take(
            &mut vm,
            reaped.err().unwrap_or_default(),
            Phase::Reap,
            &files,
            &fallback,
        );
        let output = row_output(&mut vm, &mut carried);
        let non_pass = push_test_rows(
            &mut vm,
            name,
            row,
            start.elapsed(),
            output,
            &mut outcomes,
            opts,
            &mut filtered_out,
            &files,
            &fallback,
        );
        if opts.fail_fast && non_pass {
            fail_fast_stop = true;
            break;
        }
    }

    // Suites: construct once, run lifecycle hooks around each test method.
    for suite in program.suites.iter() {
        if fail_fast_stop || vm.file_ended() {
            break;
        }
        // A suite that pushed no row drops its own setup output; what was carried from before it
        // stays for the next test (a row that took `carried` left it empty, so the cut is a no-op).
        let mark = (carried.0.len(), carried.1.len());
        run_suite(
            &mut vm,
            &program,
            suite,
            &file_label,
            &mut outcomes,
            opts,
            &mut filtered_out,
            &files,
            &fallback,
            &mut carried,
        );
        carried.0.truncate(mark.0);
        carried.1.truncate(mark.1);
        // `--fail-fast`: stop launching further suites once one produced a non-pass.
        if opts.fail_fast && outcomes.iter().any(|o| !o.verdict.is_ok()) {
            fail_fast_stop = true;
            break;
        }
    }

    // A file daemon's fault ended the file: the loops stopped early, so both counts come from the
    // program's test list. Read before the last reap: a fault that set the latch is then in its
    // cell, and the reap reports it.
    let mut not_run = 0;
    if vm.file_ended() && !fail_fast_stop {
        let suite_tests = program.suites.iter().flat_map(|suite| {
            suite
                .tests
                .iter()
                .map(move |(tname, proto)| (suite_test_name(suite, tname), *proto))
        });
        let (skipped, runs): (Vec<_>, Vec<_>) = program
            .tests
            .iter()
            .cloned()
            .chain(suite_tests)
            .partition(|(n, proto)| skips_test(&program, opts, n, *proto));
        filtered_out = skipped.len();
        not_run = runs
            .iter()
            .filter(|(n, _)| !outcomes.iter().any(|o| o.name == *n))
            .count();
    }
    reap_after_tests_row(&mut vm, &mut outcomes, &file_label, &files, &fallback);
    Ok((outcomes, filtered_out, not_run))
}

/// Append what the VM captured since the last drain to `carried`: output no row owns yet.
fn carry_output(vm: &mut Vm, carried: &mut (Vec<u8>, Vec<u8>)) {
    carried.0.extend(vm.take_out_bytes());
    carried.1.extend(vm.take_err_bytes());
}

/// A test row's captures: the `carried` setup output (taken, so only the first row gets it), then
/// the test's own.
fn row_output(vm: &mut Vm, carried: &mut (Vec<u8>, Vec<u8>)) -> (Vec<u8>, Vec<u8>) {
    carry_output(vm, carried);
    std::mem::take(carried)
}

/// A suite test's name in the report: `Suite::method`.
fn suite_test_name(suite: &crate::base::op::SuiteInfo, tname: &str) -> String {
    format!("{}::{}", suite.name, tname)
}

/// The end-of-file reap. A fault the reap returns is its own row, named by its source: it is
/// never dropped (TICKET-208, C2). An ordinary job fault is its Task outcome (TICKET-289).
fn reap_after_tests_row(
    vm: &mut Vm,
    outcomes: &mut Vec<Outcome>,
    file_label: &str,
    files: &[(u32, PathBuf)],
    fallback: &Path,
) {
    if let Err(f) = vm.reap_after_tests() {
        let source = f.source;
        let mut row = RowFaults::new();
        row.take(vm, vec![f], Phase::Reap, files, fallback);
        outcomes.push(row.ownerless(source, file_label));
    }
}

/// A failed module init's own fault, as the file's error.
fn init_error(
    vm: &mut Vm,
    e: &crate::vm::RuntimeError,
    files: &[(u32, PathBuf)],
) -> Box<FileError> {
    let rendered = format!(
        "error initializing test module: {} (line {})",
        e.message, e.span.line
    );
    let path = files
        .iter()
        .find(|(f, _)| *f == e.span.source_file())
        .map(|(_, p)| p);
    FileError {
        message: format!("error initializing test module: {}", e.message),
        rendered,
        file: path.map(|p| crate::lexer::display_path(p).to_string_lossy().into_owned()),
        line: path.map(|_| e.span.line),
        col: path.map(|_| e.span.col),
        help: None,
        captured_out: vm.take_out_bytes(),
        captured_err: vm.take_err_bytes(),
    }
    .into()
}

/// Which part of a test, a suite or a file a fault list came from. A hook's own fault reads with
/// its phase's prefix ([`Phase::prefix`]); every other fault reads as its own message.
#[derive(Clone, Copy)]
enum Phase {
    /// The module's top level.
    Init,
    Ctor,
    BeforeAll,
    BeforeEach,
    /// A free test or a suite method.
    Body,
    AfterEach,
    AfterAll,
    /// A `std.testing.cleanup` function.
    Cleanup,
    /// A test's (or a hook's) reap, or the file's last: it has no own fault.
    Reap,
}

impl Phase {
    /// The prefix of this phase's own fault, `None` for a test's body and a reap.
    fn prefix(self) -> Option<&'static str> {
        match self {
            Phase::Init => Some("error initializing test module"),
            Phase::Ctor => Some("suite construction failed"),
            Phase::BeforeAll => Some("before_all failed"),
            Phase::BeforeEach => Some("before_each failed"),
            Phase::AfterEach => Some("after_each failed"),
            Phase::AfterAll => Some("after_all failed"),
            Phase::Cleanup => Some("cleanup failed"),
            Phase::Body | Phase::Reap => None,
        }
    }
}

/// THE owner of one report row's faults. The first fault sets the verdict; each later one is an
/// `also` line. A concurrent source (a test daemon, a file daemon, an `Executor` job) keeps its
/// first fault only (Go: the first panic is the report); an own fault is kept, but for a second
/// over-memory. The `--max-heap` cap is reported once: the row keeps its first over-memory fault
/// and drops every later one, from any source and any phase (one trip reaches the row as the
/// invoke's copy and the reap's drained job; a later hook's own trip is the same cap again).
struct RowFaults {
    verdict: Verdict,
    also: Vec<Verdict>,
    /// The concurrent sources already listed.
    seen: Vec<FaultSource>,
    /// An over-memory fault is listed.
    over_memory: bool,
}

impl RowFaults {
    fn new() -> Self {
        RowFaults {
            verdict: Verdict::Pass,
            also: Vec::new(),
            seen: Vec::new(),
            over_memory: false,
        }
    }

    fn passed(&self) -> bool {
        matches!(self.verdict, Verdict::Pass)
    }

    /// Take one phase's faults, first to last. A second over-memory fault is skipped, then a
    /// concurrent source's repeat. Each site is read now: the next invoke drops the deadlock
    /// listing a site reads.
    fn take(
        &mut self,
        vm: &mut Vm,
        faults: Vec<crate::vm::Sourced>,
        phase: Phase,
        files: &[(u32, PathBuf)],
        fallback: &Path,
    ) {
        for f in faults {
            if f.err.is_over_memory {
                if self.over_memory {
                    continue;
                }
                self.over_memory = true;
            }
            match f.source {
                FaultSource::Own => {}
                FaultSource::TestDaemon | FaultSource::FileDaemon => {
                    if self.seen.contains(&f.source) {
                        continue;
                    }
                    self.seen.push(f.source);
                }
            }
            let site = traced_fault_site(vm, &f.err, f.trace, files, fallback);
            let v = match (f.source, phase.prefix()) {
                (FaultSource::Own, Some(prefix)) => Verdict::Error {
                    site,
                    msg: format!("{prefix}: {}", f.err.message),
                },
                (FaultSource::Own, None)
                | (FaultSource::TestDaemon | FaultSource::FileDaemon, _) => {
                    verdict_from_fault(f.err, site)
                }
            };
            // A skipped test whose cleanup faults is no skipped test.
            if self.verdict.is_ok() {
                self.verdict = v;
            } else {
                self.also.push(v);
            }
        }
    }

    /// The row of faults no test owns, named by their first source.
    fn ownerless(self, source: FaultSource, file_label: &str) -> Outcome {
        let name = match source {
            FaultSource::Own => "(module init)",
            FaultSource::TestDaemon => "(test daemon)",
            FaultSource::FileDaemon => "(file daemon)",
        };
        Outcome {
            name: name.to_string(),
            nested: None,
            file: file_label.to_string(),
            verdict: self.verdict,
            also: self.also,
            duration: Duration::ZERO,
            captured_out: Vec::new(),
            captured_err: Vec::new(),
        }
    }
}

/// True if `--filter` is active and the displayed test `name` does not contain the substring.
fn filtered(opts: &RunOpts, name: &str) -> bool {
    opts.filter
        .as_deref()
        .is_some_and(|pat| !name.contains(pat))
}

/// True if `--filter` keeps the test `name` with the body `proto` from running: neither its name nor
/// that of a test nested in it can match.
fn skips_test(
    program: &Program,
    opts: &RunOpts,
    name: &str,
    proto: crate::base::op::ProtoId,
) -> bool {
    opts.filter
        .as_deref()
        .is_some_and(|pat| filtered(opts, name) && !program.may_hold_test(name, proto, pat))
}

/// Push the rows of the top-level test `name`, which ended: its own (`row` holds its faults), then
/// one for each test nested in it, each under the test around it, in start order. Returns whether
/// the test did not pass.
///
/// Under `--filter` a test whose joined name has no match ran only for what is nested in it: its
/// row stays when one of those shows, or when it did not pass, and counts as filtered out else.
#[allow(clippy::too_many_arguments)]
fn push_test_rows(
    vm: &mut Vm,
    name: &str,
    row: RowFaults,
    duration: Duration,
    output: (Vec<u8>, Vec<u8>),
    outcomes: &mut Vec<Outcome>,
    opts: &RunOpts,
    filtered_out: &mut usize,
    files: &[(u32, PathBuf)],
    fallback: &Path,
) -> bool {
    let nested = vm.close_test();
    *filtered_out += nested.filtered_out;
    let file = fallback.display().to_string();
    // `own`: the time of the test alone, which its `--timeout` counts.
    let outcome = |name: String, row: RowFaults, duration, own, (out, err)| {
        let verdict = apply_timeout_overrun(row.verdict, own, opts);
        Outcome {
            name,
            nested: None,
            file: file.clone(),
            verdict,
            also: row.also,
            duration,
            captured_out: out,
            captured_err: err,
        }
    };
    let own = duration.saturating_sub(nested.duration);
    // Row 0 is the top-level test's; `outer[i]` is the row of the test around row `i`.
    let mut rows = vec![outcome(name.to_string(), row, duration, own, output)];
    let mut outer = vec![0];
    for test in nested.rows {
        let mut row = RowFaults::new();
        if !test.ended {
            let why = if test.fail_fast {
                "another test failed, and --fail-fast is on"
            } else {
                "the test around it ended first"
            };
            row.verdict = Verdict::Cancelled { why };
        }
        for f in test.faults {
            let phase = if f.cleanup {
                Phase::Cleanup
            } else {
                Phase::Body
            };
            row.take(vm, vec![f.fault], phase, files, fallback);
        }
        let around = test.outer.map_or(0, |i| i + 1);
        let depth = rows[around].nested.as_ref().map_or(0, |(_, d)| *d) + 1;
        let own = test.duration.saturating_sub(test.nested);
        rows.push(Outcome {
            nested: Some((test.name, depth)),
            ..outcome(test.path, row, test.duration, own, (test.out, test.stderr))
        });
        outer.push(around);
    }
    // Innermost first: a test starts before the ones nested in it.
    let mut failed = vec![0; rows.len()];
    let mut shown = vec![false; rows.len()];
    for i in (0..rows.len()).rev() {
        let o = &mut rows[i];
        if failed[i] > 0 && o.verdict.is_ok() {
            let tests = if failed[i] == 1 { "test" } else { "tests" };
            let msg = format!("{} nested {tests} did not pass", failed[i]);
            o.verdict = Verdict::NestedFailed { msg };
        }
        let (out, err) = (
            std::mem::take(&mut o.captured_out),
            std::mem::take(&mut o.captured_err),
        );
        (o.captured_out, o.captured_err) = kept_output(opts, &o.verdict, out, err);
        let ok = o.verdict.is_ok();
        shown[i] |= !ok || !filtered(opts, &o.name);
        if i > 0 {
            failed[outer[i]] += usize::from(!ok);
            shown[outer[i]] |= shown[i];
        }
    }
    let non_pass = !rows[0].verdict.is_ok();
    *filtered_out += shown.iter().filter(|s| !**s).count();
    // Each row right under its test's, after the rows of the tests that started there before it.
    let mut order = vec![0];
    for i in 1..rows.len() {
        let within = |mut j: usize| {
            while j != outer[i] && j > 0 {
                j = outer[j];
            }
            j == outer[i]
        };
        let at = order.iter().rposition(|&j| within(j)).expect("row 0");
        order.insert(at + 1, i);
    }
    let mut rows: Vec<Option<Outcome>> = rows.into_iter().map(Some).collect();
    outcomes.extend(
        order
            .into_iter()
            .filter(|&i| shown[i])
            .filter_map(|i| rows[i].take()),
    );
    non_pass
}

/// Drive one suite: construct the instance once, then for each test method run
/// `before_each?` → method → `after_each?` (always, even on failure, like `defer`), with
/// `before_all?`/`after_all?` framing the whole suite.
#[allow(clippy::too_many_arguments)]
fn run_suite(
    vm: &mut Vm,
    program: &Program,
    suite: &crate::base::op::SuiteInfo,
    file: &str,
    out: &mut Vec<Outcome>,
    opts: &RunOpts,
    filtered_out: &mut usize,
    files: &[(u32, PathBuf)],
    fallback: &Path,
    carried: &mut (Vec<u8>, Vec<u8>),
) {
    let hook = |name: &str| suite.hooks.get(name).copied();
    // A whole-suite setup failure (bad ctor / before_all) is reported as one ERROR per test method —
    // but a `--filter`ed-out method is skipped (and counted), same as if it had run. The first row
    // takes the `carried` output (the failed setup's own last), as pytest's first `ERROR at setup`.
    let push_all_error = |out: &mut Vec<Outcome>,
                          filtered_out: &mut usize,
                          carried: &mut (Vec<u8>, Vec<u8>),
                          row: &RowFaults| {
        for (tname, proto) in suite.tests.iter() {
            let name = suite_test_name(suite, tname);
            if skips_test(program, opts, &name, *proto) {
                *filtered_out += 1;
                continue;
            }
            let (out_bytes, err_bytes) = std::mem::take(carried);
            let (captured_out, captured_err) =
                kept_output(opts, &row.verdict, out_bytes, err_bytes);
            out.push(Outcome {
                name,
                nested: None,
                file: file.to_string(),
                verdict: row.verdict.clone(),
                also: row.also.clone(),
                duration: Duration::ZERO,
                captured_out,
                captured_err,
            });
        }
    };

    // Construct the instance. A failure here fails every test in the suite (nothing can run). A
    // crashed constructor is setup failure → ERROR-class (the test never ran), whatever the fault.
    let instance = match vm.build_suite_instance(suite.new_thunk) {
        Ok(v) => v,
        Err(faults) => {
            let mut row = RowFaults::new();
            row.take(vm, faults, Phase::Ctor, files, fallback);
            carry_output(vm, carried);
            push_all_error(out, filtered_out, carried, &row);
            return;
        }
    };

    // before_all? — a failure fails the whole suite (no test method runs); after_all still runs.
    // A hook fault is setup failure → ERROR-class.
    let mut before_all = RowFaults::new();
    if let Some(p) = hook("before_all")
        && let Err(faults) = vm.invoke_suite_method(p, instance)
    {
        before_all.take(vm, faults, Phase::BeforeAll, files, fallback);
    }
    // The suite's setup output (fields, before_all), drained before `after_all` prints its own.
    carry_output(vm, carried);
    if !before_all.passed() {
        push_all_error(out, filtered_out, carried, &before_all);
        run_after_all(vm, suite, instance, file, out, opts, files, fallback);
        return;
    }

    for (tname, proto) in suite.tests.iter() {
        let name = suite_test_name(suite, tname);
        if skips_test(program, opts, &name, *proto) {
            *filtered_out += 1;
            continue;
        }
        // A file daemon's fault ends the file; `after_all` still runs, as under `--fail-fast`.
        if vm.file_ended() {
            break;
        }
        let start = Instant::now();
        vm.open_test(&name, opts.filter.clone(), opts.fail_fast);
        // One owner takes every phase's faults: the first is the verdict, the rest `also` lines.
        let mut row = RowFaults::new();
        // before_each? — a failure is the test's failure (the method is skipped); after_each still
        // runs. A hook crash is setup failure → ERROR-class.
        if let Some(p) = hook("before_each")
            && let Err(faults) = vm.invoke_suite_method(p, instance)
        {
            row.take(vm, faults, Phase::BeforeEach, files, fallback);
        }
        // The test method itself (only if before_each passed). This is the ONE place an `assert`
        // fault reads as FAIL; any other fault in the body is ERROR (via `verdict_from_fault`).
        if row.passed()
            && let Err(faults) = vm.invoke_suite_method(*proto, instance)
        {
            row.take(vm, faults, Phase::Body, files, fallback);
        }
        // after_each? — ALWAYS runs (even on failure, like `defer`), so the invocation must NOT be
        // short-circuited. Its faults follow the test's.
        if let Some(p) = hook("after_each")
            && let Err(faults) = vm.invoke_suite_method(p, instance)
        {
            row.take(vm, faults, Phase::AfterEach, files, fallback);
        }
        let cleaned = vm.run_cleanups();
        row.take(vm, cleaned, Phase::Cleanup, files, fallback);
        // Join this test's own daemons, same policy as the free-test loop.
        if let Err(faults) = vm.reap_test_daemons() {
            row.take(vm, faults, Phase::Reap, files, fallback);
        }
        // A reap whose fault this test does not report leaves its cut jobs in the run's listing:
        // drop them, so the next test's listing is its own.
        vm.take_listing();
        let output = row_output(vm, carried);
        let non_pass = push_test_rows(
            vm,
            &name,
            row,
            start.elapsed(),
            output,
            out,
            opts,
            filtered_out,
            files,
            fallback,
        );
        // `--fail-fast`: skip the remaining methods of this suite (after_all still runs below).
        if opts.fail_fast && non_pass {
            break;
        }
    }

    // after_all? — runs after the last test method.
    run_after_all(vm, suite, instance, file, out, opts, files, fallback);
}

/// Run a suite's `after_all` hook, if it has one, and push its faults as its own `<Suite>::after_all`
/// error row (never an upgrade of the last test's verdict — CPython's `tearDownClass` reports the
/// same way: a separate error entry, the suite's own methods still counted as run). The hook's
/// reap runs either way; its faults go on the same row. A no-op when the suite has no `after_all`.
#[allow(clippy::too_many_arguments)]
fn run_after_all(
    vm: &mut Vm,
    suite: &crate::base::op::SuiteInfo,
    instance: crate::vm::value::Value,
    file: &str,
    out: &mut Vec<Outcome>,
    opts: &RunOpts,
    files: &[(u32, PathBuf)],
    fallback: &Path,
) {
    let Some(p) = suite.hooks.get("after_all").copied() else {
        return;
    };
    let start = Instant::now();
    let mut row = RowFaults::new();
    if let Err(faults) = vm.invoke_suite_method(p, instance) {
        row.take(vm, faults, Phase::AfterAll, files, fallback);
    }
    if let Err(faults) = vm.reap_test_daemons() {
        row.take(vm, faults, Phase::Reap, files, fallback);
    }
    let duration = start.elapsed();
    let captured = vm.take_out_bytes();
    let captured_stderr = vm.take_err_bytes();
    if !row.passed() {
        let (captured_out, captured_err) =
            kept_output(opts, &row.verdict, captured, captured_stderr);
        out.push(Outcome {
            name: format!("{}::after_all", suite.name),
            nested: None,
            file: file.to_string(),
            verdict: row.verdict,
            also: row.also,
            duration,
            captured_out,
            captured_err,
        });
    }
}

/// THE rule for a test's captured stdout and stderr: shown when the test did not pass, and for a
/// passing test only under `--show-output` (cargo `test` / `--show-output`, go `test` / `-v`). What
/// is not shown is dropped here, so the report prints whatever an outcome kept.
fn kept_output(
    opts: &RunOpts,
    verdict: &Verdict,
    out: Vec<u8>,
    err: Vec<u8>,
) -> (Vec<u8>, Vec<u8>) {
    if opts.show_output || !verdict.is_ok() {
        (out, err)
    } else {
        (Vec::new(), Vec::new())
    }
}

/// Collect the `*_test.chz` files for a path: a single file (must end in `_test.chz`), or every
/// `*_test.chz` under a directory (recursive). Files are returned in a stable sorted order.
fn collect_test_files(root: &Path) -> Result<Vec<PathBuf>, String> {
    if root.is_file() {
        if is_test_file(root) {
            return Ok(vec![root.to_path_buf()]);
        }
        return Err(format!("{} is not a *_test.chz file", root.display()));
    }
    if !root.is_dir() {
        return Err(format!("{} does not exist", root.display()));
    }
    let mut files = Vec::new();
    walk_dir(root, &mut files)?;
    files.sort();
    Ok(files)
}

/// Recursively gather `*_test.chz` files under `dir`.
fn walk_dir(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries =
        std::fs::read_dir(dir).map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        if path.is_dir() {
            walk_dir(&path, out)?;
        } else if is_test_file(&path) {
            out.push(path);
        }
    }
    Ok(())
}

/// True if `path`'s file name ends in `_test.chz`.
fn is_test_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.ends_with("_test.chz"))
}

#[cfg(test)]
mod test_blocks;
#[cfg(test)]
mod tests;
