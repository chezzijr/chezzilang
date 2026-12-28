//! Six gates on how this repo's tests measure a cost: `no_chz_test_divides_two_wall_clock_samples`
//! and `no_rust_test_divides_two_wall_clock_samples` ban dividing two wall-clock samples (chz, then
//! Rust); `no_new_rust_test_reads_a_wall_clock` ratchets which Rust `#[test]`s may read a wall clock
//! at all; `no_new_rust_test_sleeps_to_order_two_events` and
//! `no_new_chz_test_sleeps_to_order_two_events` ratchet a sleep used as a happens-before edge (Rust,
//! then chz); `ticket_050_deferred_tests_have_left_the_wall_clock_allowlist` pins TICKET-050's
//! twelve-test follow-up.
//!
//! `tests/chz/spec/gc_core_graph_test.chz` asserted `deep / shallow < 2.8` on two ~10 ms
//! `time.monotonic()` samples. The noise in the two samples is uncorrelated and the smaller one is
//! the denominator, so CPU load amplifies the quotient without bound: 3 red runs in 25 under 32-way
//! oversubscription, worst `got 8.157102984533584 from 10.457949ms -> 85.306567ms`, and it reddened
//! the whole `cargo test` gate twice per run because `tests/chz` runs at two worker counts
//! (TICKET-049). A cost that must be pinned gets counted, not timed; a wall-clock bound with real
//! headroom is still fine, which is why the rule keys on the division, not on the clock.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// Every file under `dir` whose extension is `ext`, sorted, so a failure names the same file every
/// run.
fn files_with_ext(dir: &Path, ext: &str, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("read_dir {}: {e}", dir.display()))
        .map(|e| e.expect("dir entry").path())
        .collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            files_with_ext(&p, ext, out);
        } else if p.extension().is_some_and(|x| x == ext) {
            out.push(p);
        }
    }
}

/// The source line of each `/` or `/=` operator in `src`, from the lexer: a `/` in string text (a
/// path) or a comment is no operator, and one inside a string hole (`"{a / b}"`) is.
fn division_lines(src: &str) -> BTreeSet<u32> {
    let toks = chezzi::lexer::tokenize(src).unwrap_or_else(|e| panic!("lex: {e:?}"));
    let mut lines = BTreeSet::new();
    chezzi::lexer::each_token(&toks, &mut |tok, _| {
        if let chezzi::lexer::Token::Slash | chezzi::lexer::Token::SlashEq = tok.kind {
            lines.insert(tok.span.line);
        }
    });
    lines
}

#[test]
fn a_division_is_an_operator_token_not_a_slash_char() {
    let src = "a := x / y\nb := \"q/\" + r\"*/\"\nc := \"{f(\"/a\")}\"\n# a/b\nd := \"{t / 2}\"\ne /= 2\n";
    assert_eq!(division_lines(src), BTreeSet::from([1, 5, 6]));
}

#[test]
fn no_chz_test_divides_two_wall_clock_samples() {
    let mut files = Vec::new();
    files_with_ext(Path::new("tests/chz"), "chz", &mut files);
    assert!(
        !files.is_empty(),
        "tests/chz holds no .chz files -- the scan is looking in the wrong place"
    );
    let mut bad = Vec::new();
    for path in &files {
        let text =
            fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        if !text.contains("time.monotonic()") {
            continue;
        }
        let lines: Vec<&str> = text.lines().collect();
        for line in division_lines(&text) {
            let code = lines.get(line as usize - 1).map_or("", |l| l.trim());
            bad.push(format!("{}:{line}: {code}", path.display()));
        }
    }
    assert!(
        bad.is_empty(),
        "a tests/chz test that samples time.monotonic() must not divide -- a ratio of two \
         wall-clock samples amplifies scheduler noise without bound (TICKET-049). Count the work \
         in a Rust test, or assert a bound with headroom:\n{}",
        bad.join("\n")
    );
}

/// The Rust `#[test]`s that read a wall clock today, sorted.
///
/// TICKET-049 kept a wall-clock bound with real headroom legal, so this is a RATCHET, not a ban.
/// A name may join the list, but only deliberately, in the commit that adds the clock, with the
/// reason in that commit message. A test converted to a counted measure must be DELETED from the
/// list in the same commit that converts it.
const CLOCK_READING_TESTS: [&str; 17] = [
    "a_chezzi_hang_python_survives_is_a_finding",
    // phase 4 Part B, `src/test_runner/tests.rs`. The `.elapsed()` is the whole point: a pool a test
    // never shuts down must be cancelled at the test's end, so the test returns well under the job's
    // 800 ms; `defer ex.shutdown()` must WAIT for it, so it takes at least that long. No counted
    // probe can report "the test did not wait" -- the wait is the absent event. Bounds have 100 ms
    // of headroom either side of 800 ms.
    "a_tests_pool_is_cancelled_at_its_end_unless_a_defer_joins_it",
    // TICKET-114's repro: its `.elapsed()` is an outer HANG bound around a `systemd-run` child (a
    // hung child never exits, so there is nothing to count); it asserts the child's exit status.
    "d3_thousands_of_fibers_does_not_hang_under_a_narrow_cpu_quota",
    "d5_blocking_sleeps_run_concurrently_not_serialized",
    "d5_owe3_path_c_sleep_in_callback_demotes_frees_worker",
    "deadline_past_fires_immediately",
    // TICKET-205. The grid bounds how long a victim waits behind a spinner; a starved victim never
    // acts, so there is no event to count. One absolute bound with 20x headroom (0.1 s vs 2 s).
    "every_victim_acts_while_the_spinner_runs",
    "blocking_native_is_an_entry_cancellation_checkpoint",
    // TICKET-151 (W14-40): the bound is a LIVENESS deadline, not a cost measure -- the test
    // withholds stdin and asks whether a runnable sibling printed before the read returned.
    // "The sibling never ran" has no counted measure; the clock is the outer bound on how
    // long it may stay silent, the same shape as `d3_thousands_of_fibers_does_not_hang_under_a_narrow_cpu_quota`.
    "sibling_runs_while_a_callback_blocks_on_stdin",
    // TICKET-151: the same liveness deadline for a DIRECT `io.input` (no callback, no spin); the
    // clock starts at spawn because the fixture prints nothing before the read.
    "sibling_runs_while_a_direct_stdin_read_blocks",
    // M2.9 (vm/gc_coord.rs): the test checks the stop timer itself. It spins until the clock
    // moves and asserts an order (the spin <= the recorded stop <= the whole call), not a bound.
    "stop_stats_time_the_whole_stop",
    // M2.4 fix 1 (vm/rvec.rs): the clock only holds a read open for 50 ms so the take must wait;
    // the assert is the order (`read_done` before the take returns), not a time.
    "take_waits_for_a_read_in_progress",
    // threads_one_serializes_cpu_bound_parallel_tasks / _nested_eager_parallel_tasks (TICKET-059):
    // both now read the clock in tests/support/child_rusage.rs, not in their own bodies -- same
    // precedent as many_idle_workers_do_not_thundering_herd_on_yield, never listed here.
    "ticket_016_bounded_update_guard_acquire_yields_instead_of_blocking",
    "timeout_aborts_a_netpoller_parked_test",
    "timeout_aborts_a_sleeping_test_everywhere",
    "timer_fires_after_its_deadline",
    "timer_many_all_fire_on_one_thread",
];

/// This file's own name, for the whole-file scans below to skip. Every gate in this file holds the
/// thing it bans as a string literal, so a scan wide enough to be useful reaches its own source
/// (measured 2026-09-05: `SELF-FLAG: div_duration_f64( present` and a self-flag on
/// `NON_WALL_CLOCK_DURATION_RATIOS`'s own entry). Nothing in this file times anything, so skipping it
/// by name costs nothing real (TICKET-059).
const GATE_FILE: &str = "no_wall_clock_ratio_gates.rs";

/// A `.rs` file : line-text pair that divides two wall-clock-shaped `Duration` accessors but is NOT a
/// wall-clock ratio -- `tests/chezzi_threads_sys_time.rs`'s `sys.as_secs_f64() / user.as_secs_f64()`
/// divides two CPU-TIME samples taken from ONE `wait4` rusage call, so load cannot amplify the
/// quotient the unbounded way two wall-clock samples do (TICKET-049's escape hatch: "A future timing
/// test that genuinely needs a division must change this test and say why in the same commit").
/// It is not immune, though: contention moves CPU time from user to sys, measured 0.0023 idle vs
/// 0.0159 under the full suite's load, which is why that test takes the best of three runs.
/// Matched by the expression's TEXT, not a line number, so the entry survives an edit above it and
/// breaks if the expression itself changes.
///
/// `tests/runner_budget_process_wide.rs`'s `cpu / wall.as_secs_f64()` (TICKET-230) divides ONE child
/// run's CPU time (user + sys from its `wait4` rusage) by that same run's wall time. That is a cores
/// measurement of one run, not a ratio of two wall-clock samples: a busy box can only lower it, so
/// load cannot turn the `<= bound` assertion red (DEC-059).
const NON_WALL_CLOCK_DURATION_RATIOS: [(&str, &str); 2] = [
    (
        "tests/chezzi_threads_sys_time.rs",
        "ratio.min(sys.as_secs_f64() / user.as_secs_f64())",
    ),
    (
        "tests/runner_budget_process_wide.rs",
        "let cores_used = cpu / wall.as_secs_f64();",
    ),
];

/// Every `path:line: text` under `src/` and `tests/` that divides two `Duration`-shaped wall-clock
/// samples -- the RUST half of TICKET-049's ratio ban (the original scanned only `tests/chz`).
///
/// WHOLE-FILE, not `#[test]`-body: `tests/chezzi_threads_sys_time.rs` keeps its clock read inside a
/// helper fn (`child_rusage::run_timed`), so a body-only scan would miss it. Joins each file's
/// non-comment lines with a space and collapses whitespace runs to one, so a division split across two
/// source lines is still caught. Flags a `/` (never `//`) that has one of `as_secs_f64()`,
/// `as_secs_f32()`, `as_millis()`, `as_micros()`, `as_nanos()` within 60 characters on BOTH sides, or a
/// file that calls `div_duration_f64(`; a flag is exempt when the file's
/// [`NON_WALL_CLOCK_DURATION_RATIOS`] entry appears inside its 121-character window.
fn wall_clock_ratio_lines() -> Vec<String> {
    let mut files = Vec::new();
    files_with_ext(Path::new("src"), "rs", &mut files);
    files_with_ext(Path::new("tests"), "rs", &mut files);
    let accessors = [
        "as_secs_f64()",
        "as_secs_f32()",
        "as_millis()",
        "as_micros()",
        "as_nanos()",
    ];
    let mut bad = Vec::new();
    for path in &files {
        if path.file_name().is_some_and(|n| n == GATE_FILE) {
            continue;
        }
        let text =
            fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        let display = path.display().to_string();
        let allow = NON_WALL_CLOCK_DURATION_RATIOS
            .iter()
            .find(|(f, _)| display.ends_with(f))
            .map(|(_, expr)| *expr);
        let joined: String = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.starts_with("//"))
            .collect::<Vec<_>>()
            .join(" ");
        let collapsed = joined.split_whitespace().collect::<Vec<_>>().join(" ");
        let chars: Vec<char> = collapsed.chars().collect();
        for i in 0..chars.len() {
            if chars[i] != '/' || chars.get(i + 1) == Some(&'/') {
                continue;
            }
            let start = i.saturating_sub(60);
            let end = (i + 60).min(chars.len());
            let before: String = chars[start..i].iter().collect();
            let after: String = chars[i..end].iter().collect();
            let window: String = chars[start..end].iter().collect();
            if let Some(expr) = allow
                && window.contains(expr)
            {
                continue;
            }
            if accessors.iter().any(|a| before.contains(a))
                && accessors.iter().any(|a| after.contains(a))
            {
                bad.push(format!("{display}: {window}"));
            }
        }
        if collapsed.contains("div_duration_f64(") && allow != Some("div_duration_f64(") {
            bad.push(format!("{display}: div_duration_f64( present"));
        }
    }
    bad
}

#[test]
fn no_rust_test_divides_two_wall_clock_samples() {
    let bad = wall_clock_ratio_lines();
    assert!(
        bad.is_empty(),
        "a Rust test that divides two wall-clock samples amplifies scheduler noise without bound, \
         the same way TICKET-049 banned it in tests/chz -- count the work instead, or assert a bound \
         with headroom on one sample. If the division is over two CPU-time samples from a single \
         rusage call (immune to that amplification), add it to NON_WALL_CLOCK_DURATION_RATIOS and say \
         why in the same commit:\n{}",
        bad.join("\n")
    );
}

/// For each line of the Rust source `text`: does it start inside a string literal?
fn lines_inside_strings(text: &str) -> Vec<bool> {
    let b = text.as_bytes();
    let mut starts = vec![false];
    // `Some(None)`: a plain string; `Some(Some(n))`: a raw string that ends at `"` and `n` `#`.
    let mut string: Option<Option<usize>> = None;
    let mut i = 0;
    while i < b.len() {
        match string {
            Some(None) if b[i] == b'\\' && b.get(i + 1) != Some(&b'\n') => i += 1,
            Some(None) if b[i] == b'"' => string = None,
            Some(Some(n)) if b[i] == b'"' && b[i + 1..].iter().take(n).all(|c| *c == b'#') => {
                string = None;
                i += n;
            }
            Some(_) => {}
            None if b[i..].starts_with(b"//") => {
                while i + 1 < b.len() && b[i + 1] != b'\n' {
                    i += 1;
                }
            }
            None if b[i..].starts_with(b"'\"'") || b[i..].starts_with(b"'\\") => i += 2,
            None if b[i] == b'"' => {
                let hashes = b[..i].iter().rev().take_while(|c| **c == b'#').count();
                let raw = i > hashes && b[i - hashes - 1] == b'r';
                string = Some(raw.then_some(hashes));
            }
            None => {}
        }
        if b.get(i) == Some(&b'\n') {
            starts.push(string.is_some());
        }
        i += 1;
    }
    starts
}

/// The name of every `#[test]` fn under `src` and `tests` whose body contains any of `needles`.
///
/// A body runs from the `fn` line to the first line that is exactly that `fn`'s own indentation
/// followed by `}`, outside a string literal (a Chezzi program in a multi-line string has such
/// lines too). rustfmt guarantees that line closes the fn, and unlike brace counting the rule is
/// immune to a brace inside a string literal: measured 2026-09-03, brace counting attributed a
/// clock to `interpolation_multiline_reports_the_fragments_real_line` (which reads none) and
/// missed `ticket_016_bounded_update_guard_acquire_yields_instead_of_blocking` (which reads one).
///
/// **Every caller must be a plain fn, never a `#[test]` itself** -- the walk reads every line from
/// the `fn` line to its closing brace, so a needle written directly in a `#[test]` body matches
/// that body. Measured 2026-09-05: putting all three needles below in their own `#[test]` bodies
/// made the gate name itself (`elapsed -> ['no_new_rust_test_reads_a_wall_clock']`, `sleeps ->
/// ['no_new_rust_test_sleeps_to_order_two_events', 'no_new_chz_test_sleeps_to_order_two_events']`),
/// while every needle kept in a non-`#[test]` wrapper (as below) reports `[]` for both.
fn tests_matching(needles: &[&str]) -> BTreeSet<String> {
    let mut files = Vec::new();
    files_with_ext(Path::new("src"), "rs", &mut files);
    files_with_ext(Path::new("tests"), "rs", &mut files);
    assert!(
        !files.is_empty(),
        "no .rs file under src/ or tests/ -- the scan is looking in the wrong place"
    );
    let mut found = BTreeSet::new();
    for path in &files {
        let text =
            fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        let lines: Vec<&str> = text.lines().collect();
        let in_string = lines_inside_strings(&text);
        let mut i = 0;
        while i < lines.len() {
            if lines[i].trim() != "#[test]" {
                i += 1;
                continue;
            }
            let Some(decl) =
                (i + 1..lines.len()).find(|&j| lines[j].trim_start().starts_with("fn "))
            else {
                break;
            };
            let head = lines[decl];
            let sig = head.trim_start();
            let indent = &head[..head.len() - sig.len()];
            let close = format!("{indent}}}");
            let name: String = sig[3..]
                .trim_start()
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            let mut end = decl + 1;
            let mut hit = false;
            while end < lines.len() && !(lines[end] == close && !in_string[end]) {
                hit = hit || needles.iter().any(|n| lines[end].contains(n));
                end += 1;
            }
            if hit {
                found.insert(name);
            }
            i = end + 1;
        }
    }
    found
}

/// The name of every `#[test]` fn under `src` and `tests` whose body holds a `.elapsed()` line.
fn clock_reading_tests() -> BTreeSet<String> {
    tests_matching(&[".elapsed()"])
}

/// The name of every `#[test]` fn under `src` and `tests` whose body holds `thread::sleep(` or
/// `sleep_ms(` -- a sleep used to ORDER two events is the same defect class as a clock read (a
/// producer-reaches-a-point-before-a-consumer-looks-at-it guess about scheduling), reads no clock
/// and asserts no duration, so neither existing gate catches it (TICKET-059/TICKET-060). Never a
/// bare `sleep(`: `usleep(` in the FFI fixture at `tests/ffi_stored_callback.rs` would otherwise add
/// a false name.
fn sleep_synchronised_tests() -> BTreeSet<String> {
    tests_matching(&["thread::sleep(", "sleep_ms("])
}

/// A sleep used to order two events, in one of the 68 Rust `#[test]`s TICKET-059 ratcheted here.
///
/// This 68-name golden is NOT a hand count -- the previous plan pass wrote `67` by hand and the gate
/// rejected it (the walk returns 68). Obtain it by compiling once with an empty array and copying
/// the "sleeps but is not listed" list `no_new_rust_test_sleeps_to_order_two_events` reports,
/// verbatim, the same way `stack_trace_reports_call_chain`'s golden was obtained.
const SLEEP_SYNCHRONISED_TESTS: [&str; 111] = [
    // `tests/signal_cli.rs`. The sleep is the input under test: each round sends the Ctrl-C a few
    // microseconds later, to hit every moment of a child's start (`fork`, `exec`). Nothing can signal
    // from there. The assertions hold for every moment.
    "ctrl_c_while_the_child_starts_is_not_lost",
    "a_child_on_its_way_to_exec_does_not_report_its_signal_to_the_program",
    // `tests/timer_wait_count.rs`. Its `time.sleep_ms(50)` is inside the fixture .chz program's
    // SOURCE STRING: the sender waits so the `wait` parks with its timer arm armed before the recv
    // arm wins (the shape under test is a timer left armed with no waiter). The Rust test orders
    // nothing with it; the deadlock assertion holds for either order.
    "a_timer_left_by_one_test_does_not_hide_the_next_tests_deadlock",
    "cousin_fed_recovered_deadlock_is_fatal_not_a_hang_at_two_and_four_workers",
    // TICKET-208, `tests/executor_task_grid.rs`. Every `time.sleep_ms` of these five is inside a
    // fixture .chz program's SOURCE STRING: a job's long work (3 s, 6 s) that a cut must end, or a
    // delay before a fault whose assertion holds for either arrival order. None is a
    // happens-before edge in the Rust test's own control flow; the ordering edges are channel
    // handshakes (DEC-050).
    "a_cut_joiner_leaves_inside_the_bound_and_the_job_survives",
    "a_fire_and_forget_fault_leaves_main_running_in_every_state",
    "a_test_run_ignores_a_job_fault_that_lands_past_a_passing_test",
    "a_test_run_ignores_a_top_level_job_fault",
    "executor_limit_caps_running_jobs",
    "executor_limit_cancel_ends_held_jobs",
    "executor_limit_cancel_never_starts_a_held_job",
    "a_bailed_join_stops_its_jobs_from_starting_new_work",
    "an_exit_runs_no_defer_of_a_cancelled_sibling",
    "an_exit_cuts_a_running_defer_body",
    "an_exit_cuts_a_spinning_defer_body_of_a_cancelled_sibling",
    "a_finished_jobs_output_survives_a_timeout_bail",
    // TICKET-118. Its 300ms `time.sleep_ms` is inside the fixture .chz program's SOURCE STRING, not
    // a happens-before edge in this Rust test's own control flow -- the test asserts the child's
    // final rc and stderr, not an ordering the sleep enforces here (the negative control: NO
    // cancel, so this must still fault).
    "a_job_nursery_deadlock_with_no_shutdown_still_faults",
    "a_leaked_job_from_a_top_level_executor_still_aborts_a_later_test",
    "a_leaked_jobs_exit_is_attributed_to_the_test_that_leaked_it",
    "a_live_timer_still_delivers_under_a_generous_timeout",
    "a_normally_completing_nursery_is_untouched_without_an_exit",
    // phase 4 Part B, `src/vm/golden_tests/std_parity.rs`. The 300 ms `time.sleep_ms` is inside the
    // fixture .chz program's SOURCE STRING: it is the job a run that never shuts its pool must kill
    // at `main`'s end, under `gc_stress`. The Rust test orders nothing with it (the assertion is "no
    // output and no UAF"); the sleep is the work that must NOT happen.
    "a_pool_not_shut_down_is_killed_at_main_end_under_gc_stress",
    "a_sleeping_nursery_task_is_untouched_without_an_exit",
    // phase 4 Part B, `tests/cancel_wake_grid.rs`. Every `time.sleep_ms` is inside a fixture .chz
    // program's SOURCE STRING: the sleeps are the task work whose END must wake the party it frees
    // (a join-parked nursery owner, a held pool job). The Rust test's ordering edges are the pool's
    // channel handshakes; no sleep in this test's own control flow orders anything.
    "a_task_end_still_wakes_what_it_frees",
    // phase 4 Part B, `src/test_runner/tests.rs`. The 800 ms `time.sleep_ms` is inside the fixture
    // .chz program's SOURCE STRING: it is the job a test either abandons (cancelled at the test's
    // end) or joins (`defer ex.shutdown()`). Rust reads `.elapsed()` around the run, never a sleep.
    "a_tests_pool_is_cancelled_at_its_end_unless_a_defer_joins_it",
    // TICKET-101. Its 300ms `time.sleep_ms` is inside the fixture .chz program's SOURCE STRING, not
    // a happens-before edge in this Rust test's own control flow -- the test asserts the child's
    // final rc and stdout, not an ordering the sleep enforces here.
    "an_ancestor_send_wakes_a_receiver_parked_in_a_deeper_nursery",
    "a_test_fn_that_exits_does_not_poison_later_blocking_tests",
    "abort_diagnoses_even_with_a_full_unread_stdout_pipe",
    "cancel_cascade_crosses_tasks",
    "cancel_trip_wakes_parked_wait_under_parallel",
    "connect_to_dead_port_reports_refused",
    // TICKET-114: the sleep is a POLL INTERVAL on `try_wait` against the 60 s hang bound (DEC-095's
    // exemption) -- a hung child never closes its pipes, so `output()` would wedge the test binary.
    "d3_thousands_of_cpu_fibers_all_complete",
    // TICKET-114's repro: the sleep is a POLL INTERVAL on `try_wait` against a hang bound (DEC-095's
    // exemption) -- a hung child never closes its pipes, so `output()` would wedge the test binary.
    "d3_thousands_of_fibers_does_not_hang_under_a_narrow_cpu_quota",
    "d5_blocking_sleeps_run_concurrently_not_serialized",
    "d5_owe3_path_c_accept_in_callback_demotes",
    "d5_owe3_path_c_recv_in_native_map_callback_demotes",
    "d5_owe3_path_c_sleep_in_callback_correct",
    "d5_owe3_path_c_sleep_in_callback_demotes_frees_worker",
    "d5_owe3_path_c_socket_read_in_callback_demotes",
    "d5_owe3_recv_in_iter_map_callback_parks",
    "deregister_reinjects_and_disarms",
    "drain_family_reinjects_matching_and_disarms",
    "eager_job_os_exit_beats_a_blocked_nurserys_deadlock_verdict",
    // phase 4 Part B, `tests/exit_status.rs`. The 500 ms `time.sleep_ms` is inside the fixture .chz
    // program's SOURCE STRING: it keeps `main` alive while the sibling job spins, so the exit must
    // cut the spinner. The Rust test asserts the child's rc 3 and a prompt exit, not an ordering.
    "eager_job_os_exit_kills_a_cpu_spinning_sibling_job",
    "eager_job_os_exit_kills_a_recv_parked_nursery_task",
    "eager_job_os_exit_kills_a_sleeping_nursery_task",
    "eager_job_os_exit_kills_an_in_callback_sleep",
    "eager_job_os_exit_terminates_a_recv_blocked_main",
    "eager_job_os_exit_terminates_a_socket_blocked_main",
    // TICKET-205. A poll interval against a deadline while a child process runs, not an ordering.
    "every_victim_acts_while_the_spinner_runs",
    // TICKET-205. A poll interval against a deadline while a child process runs, not an ordering.
    "executor_job_spin_does_not_starve_second_executor_job_at_t1",
    // TICKET-103. Same reason as the TICKET-095 entries below — a poll interval against a deadline,
    // over a child that may hang and never close its pipes, not a happens-before edge.
    "fixed_nested_nursery_shapes_complete_at_every_worker_count",
    "gc_mark_walk_does_not_deadlock_on_a_cyclic_core_graph",
    // TICKET-101. Same reason as `nested_nursery_deadlock_faults_at_one_worker_like_every_other_count`
    // below -- a poll interval against a deadline, over a child that hangs before the fix and never
    // closes its pipes, not a happens-before edge.
    "genuine_deadlock_two_nurseries_deep_faults_instead_of_hanging",
    "max_heap_byte_walk_does_not_deadlock_on_a_cyclic_core_graph",
    "module_top_level_fault_is_delivered_twice_and_truncates_after_recover",
    "module_top_level_loop_back_edge_is_not_a_cancel_checkpoint",
    "native_time_now_is_int_monotonic_is_float",
    // TICKET-095. Its sleep is a POLL INTERVAL, not a happens-before edge: the test spawns
    // `chezzi run` on a program that hangs before the fix and polls `try_wait` against a
    // deadline. A hung child never closes its pipes, so `output()` would wedge this test
    // binary instead of failing it, and a child process exposes no channel, latch or counted
    // probe to wait on.
    "nested_nursery_deadlock_faults_at_one_worker_like_every_other_count",
    // TICKET-103. Same reason as the entry above — a poll interval against a deadline, over a
    // genuine-deadlock child that would hang if the fix broke its verdict.
    "nested_nursery_genuine_deadlocks_still_fault_at_every_worker_count",
    "net_read_partial_timeout_then_clean_timeout_is_not_incomplete",
    // TICKET-095. Same reason as the entry above — a poll interval against a deadline, not a
    // happens-before edge — over the `recover` variant of the same repro.
    "recovered_nested_nursery_deadlock_is_fatal_at_one_worker",
    // TICKET-135 (W14-39): a deadline poll, not a happens-before edge.
    "a_sibling_fault_cancels_a_task_parked_in_its_nested_nursery_body_at_every_worker_count",
    "net_read_poll_once_mid_codepoint_errs_incomplete_not_timeout",
    "net_read_timeout_bounds_the_in_callback_demote_path",
    "net_read_timeout_bounds_whole_call_across_codepoint_parks",
    "net_write_timeout_when_buffer_full",
    "no_event_does_not_inject",
    "a_blocking_defer_body_completes_when_the_task_is_cancelled",
    "blocking_native_is_an_entry_cancellation_checkpoint",
    // phase 4 Part B, `src/vm/tests/executor_std.rs`. The 200 ms `time.sleep_ms` is inside the
    // fixture .chz program's SOURCE STRING: it is the running job's work, which keeps the pool's one
    // worker busy so every queued job is still queued when `main` ends. The Rust test asserts the
    // captured output is only `main done`, not an ordering it enforces.
    "queued_jobs_do_not_run_when_main_ends",
    "read_without_timeout_still_parks_forever",
    "reaps_idle_thread",
    "register_with_deadline_times_out_when_fd_never_ready",
    "respects_cap",
    // TICKET-118 (W13-8). Its 300ms `time.sleep_ms` sits inside the fixture .chz program's SOURCE
    // STRING, not in this Rust test's own control flow -- the same reason as
    // `an_ancestor_send_wakes_a_receiver_parked_in_a_deeper_nursery` above. The edge it guesses at
    // (the job reaching its nursery park before `cancel()`) is why TICKET-118 ADDS the
    // handshake-synchronised twin DEC-050 asks for rather than converting this one: this is the
    // ticket's declared `test_file`, and a planning stage may not repoint that field.
    // TICKET-118. Its 300ms `time.sleep_ms` is inside the fixture .chz program's SOURCE STRING, not
    // a happens-before edge in this Rust test's own control flow -- the test asserts the child's
    // final rc and stdout, not an ordering the sleep enforces here.
    "cancel_cancels_a_depth_two_nursery_child",
    "cancel_cancels_a_jobs_nursery_child_blocked_on_recv",
    // TICKET-101. The sleep is a deadline poll (20ms) over a child process that hangs before the
    // fix and never closes its pipes, not a happens-before edge between two events in this test.
    "sibling_send_wakes_receiver_in_a_deeper_nursery_at_eight_workers",
    "socket_read_bytes_recovers_the_sticky_invalid_utf8_carry",
    "the_deadline_does_not_truncate_a_defer_whose_recv_can_complete",
    // phase 4 Part B, `tests/exit_status.rs`. The 500 ms `time.sleep_ms` is inside the fixture .chz
    // program's SOURCE STRING: it keeps `main` alive while the sibling job spins, so the exit must
    // cut the spinner. The Rust test asserts the child's rc and prompt exit, not an ordering.
    "the_defer_suppression_does_not_rescue_a_spinning_flagless_party",
    // TICKET-073b. Its sleep is a SAMPLING INTERVAL, not a happens-before edge: the test polls
    // `/proc/<pid>/task` for the peak live-thread count while the child runs, and a peak has no
    // channel, counted probe or latch that can report it -- the child never observes the sampler.
    // A channel receive would be the wrong shape too: the count must be read repeatedly DURING the
    // run, not once at a synchronisation point.
    "threads_stay_bounded_for_a_nursery_nested_in_a_spawned_task",
    "ticket_016_cross_box_update_cycle_faults",
    "ticket_016_cross_task_set_racing_update_is_not_lost",
    "ticket_063_guard_waiter_is_not_faulted_while_a_sibling_can_feed_the_holder",
    "timeout_aborts_a_sleeping_test_everywhere",
    // TICKET-200. The `time.sleep_ms` is inside the fixture .chz program's SOURCE STRING; the test
    // asserts the report `chezzi test --timeout=500` prints, not an ordering here.
    "unjoined_job_fault_before_timeout_is_not_reported",
    "vm_wait_in_native_callback_demotes_under_parallel",
    "vm_wait_timer_loses_to_send_in_native_callback_parallel",
    "w8_7_demoted_fiber_yield_after_demote_does_not_strand_replacement",
    "write_all_fd_delivers_through_a_full_nonblocking_fd",
    // TICKET-181. Its 50ms `time.sleep_ms` is inside the fixture .chz program's SOURCE STRING, not
    // a happens-before edge in this Rust test's own control flow -- it delays the sibling's write so
    // the callback's `peer.read` would block. The fixed engine prints `['ok']` in either order.
    "x2_socket_read_in_main_callback_blocks_and_reads",
    // TICKET-188. Their 50ms and 3000ms `time.sleep_ms` are inside the fixture .chz programs' SOURCE
    // STRINGS, not a happens-before edge in these Rust tests' own control flow -- the child faults
    // after 50ms while its owner is blocked; the tests assert the owner is cut.
    "child_fault_cuts_owner_blocked_in_socket_read",
    "child_fault_cuts_spawned_owner_in_sleep",
    // TICKET-195. Same reason as the TICKET-188 entries: every `time.sleep_ms` is inside the fixture
    // .chz program's SOURCE STRING (a child faults while its owner waits), never a happens-before
    // edge in the Rust test's own control flow.
    "child_fault_survives_owner_stuck_defer",
    "cut_owner_defer_fault_ranks_below_the_child_fault",
    "cut_owner_trace_is_the_childs_trace",
    // TICKET-289, `src/vm/tests/sched_wake.rs`. Its 50ms `time.sleep_ms` is inside the fixture .chz
    // program's SOURCE STRING: it delays the nursery child's fault until the owner job is parked in
    // `send`. The Rust test orders nothing with it; the `CHEZZI_TEST_FINISH_DRAIN_WINDOW` hook holds
    // the gap between `finish` and `drain_family` open, and the assertion holds for either arrival
    // order of the fault.
    "a_job_parked_in_send_whose_child_faulted_is_not_called_deadlocked",
    // TICKET-289, `src/test_runner/tests.rs`. Its `time.sleep_ms(1000)` is inside the fixture .chz
    // programs' SOURCE STRINGS: it is the `defer` cleanup that the 300 ms `--timeout` cuts. It orders
    // no two events in the Rust test's own control flow.
    "a_hard_halt_in_a_defer_is_never_bound_by_recover_at_every_route",
    // M4b, `src/vm/tests/sched_wake.rs`. Its `time.sleep_ms` calls are inside the fixture .chz
    // programs' SOURCE STRINGS: the 50 ms delays the child's fault until the owner is parked at the
    // inner join, and the 300 ms keeps the `spawned_owner` sibling alive. The Rust test orders
    // nothing with them; the `CHEZZI_TEST_PRE_FINISH_WINDOW` hook holds the gap between the trip
    // and `finish` open, and the assertion holds for either arrival order of the fault.
    "an_owner_at_an_inner_join_is_cut_when_its_childs_fault_is_not_yet_recorded",
    // `tests/hook_conformance_grid.rs`, the cancel cell: a job that must be INSIDE the sleep when
    // cancelled (the owner sleeps inside `next`/`eq`/`add` when the sibling faults).
    "every_hook_consumer_gives_the_same_failure_path",
    // `tests/callback_park_grid.rs`, defer drains on frames. Every `time.sleep_ms` is inside a
    // fixture .chz program's SOURCE STRING, never a happens-before edge in the Rust test's own
    // control flow: the sibling's fault lands while the task waits in its `defer` (the seeded
    // yield mid-drain is the shape under test), and the `sleep` cell's sleep IS the verdict path
    // under test (a timer sleep before the stuck wait). The assertions hold the deadlock report.
    "a_stuck_defer_after_a_fault_is_the_deadlock_across_a_yield",
    "stuck_cleanup_is_the_deadlock_on_every_former_verdict_path",
    // `tests/cancel_wake_grid.rs`. Its `time.sleep_ms(2000)` is inside the fixture .chz program's
    // SOURCE STRING: the 2000 sleeps are the wait under test (`ticks=0`). It orders no two events
    // in the Rust test's own control flow.
    "two_thousand_sleepers_wake_on_their_timer_without_a_poll",
    // Plan 2026-11-21 Task 9, `src/vm/tests/sched_wake.rs`. The 300 ms `time.sleep_ms` is in a
    // `defer` inside the fixture's SOURCE STRING: it keeps the cancelled child running while the
    // halted join reads the halt, so the join reaches its handover wait. The fixed code passes in
    // either order.
    "a_halted_defer_join_never_runs_children_on_a_handed_over_stack",
    // Plan 2026-11-27 Task 2, `tests/test_fault_owner_grid.rs` cell 40. Both `time.sleep_ms` calls
    // are inside the fixture's SOURCE STRING: the body's `--max-heap` trip (by ~40 ms on the debug
    // binary) stops its daemon's sleep, so the panic due at 250 ms never comes while the body's
    // `defer` waits (600 ms). The daemon must be asleep, not at a channel, and only time shows that
    // the panic did not come. It orders nothing in the Rust test itself.
    "c40_over_memory_stops_a_sleeping_test_daemon",
    // Plan P2 Unit 1, `src/vm/tests/sched_wake.rs`. Both 50 ms `time.sleep_ms` calls are inside the
    // fixture .chz programs' SOURCE STRINGS and ARE the order under test: the receiver must be
    // PARKED in `recv_from` before the sender's datagram (or before the sibling's fault) arrives.
    // A channel handshake cannot prove the park — the sender could deposit the datagram before the
    // receiver reaches the syscall, in which case the wake path is never exercised. The Rust tests
    // assert the wake/cut, and hold for either arrival order once parked.
    "p2_udp_recv_from_parks_and_wakes_on_data",
    "p2_udp_recv_from_cancelled_waiter_is_cut",
    // `src/vm/jit_tests.rs`. The `time.sleep_ms` is inside a `defer` in the fixture .chz program's
    // SOURCE STRING: it keeps the cancelled child alive while the owner parks to join it, the state
    // under test. No channel can prove that park. The assertion holds for either order.
    "a_cancel_in_compiled_code_parks_the_owner",
    // Plan 2026-12-28-cancel-io, `tests/request_stream.rs`. Both sleeps are inside the fixture .chz
    // program's SOURCE STRING: the 200 ms lets the call get into its wait before the sibling's fault,
    // which nothing can signal from there, and a fault that lands first ends the call too. The 5 ms
    // is a poll interval until the thread of the call is gone.
    "a_fault_of_a_sibling_ends_a_held_call",
    // Plan 2026-12-28-cancel-io, `tests/halt_ladder_deadline.rs`. A poll interval in the fixture's
    // SOURCE STRING: a later test waits until `/proc` shows no child of the killed calls.
    "a_timed_out_call_leaves_no_child_and_no_signal_handler",
];

#[test]
fn no_new_rust_test_sleeps_to_order_two_events() {
    let found = sleep_synchronised_tests();
    let allowed: BTreeSet<String> = SLEEP_SYNCHRONISED_TESTS
        .iter()
        .map(|s| String::from(*s))
        .collect();
    let added: Vec<&String> = found.difference(&allowed).collect();
    let removed: Vec<&String> = allowed.difference(&found).collect();
    assert!(
        added.is_empty() && removed.is_empty(),
        "a sleep used as a happens-before edge is a guess about scheduling and must become a \
         channel receive, a counted probe, or a latch (TICKET-060, DEC-050); if it genuinely can't \
         be, list the test in SLEEP_SYNCHRONISED_TESTS in the same commit and say why. Converting a \
         listed test off a sleep means deleting its entry in the same commit.\nsleeps but is not \
         listed: {added:?}\nlisted but does not sleep: {removed:?}"
    );
}

/// The `tests/chz` sites that keep a `time.sleep_ms` for a reason recorded on the entry, because
/// nothing else can express the wait: a parked rendezvous sender or a job that must be INSIDE the
/// sleep when cancelled has no Chezzi-visible predicate, and one entry asserts a window a value must
/// NOT change across, which is a legitimate clock use, not a happens-before guess (TICKET-059/060).
const CHZ_SLEEP_SITES: [(&str, &str); 35] = [
    // The pace of a slow reader: a write of 20 MB must reach its 300 ms limit while each wait for room
    // stays short. It orders no result: the write ends of its limit at any slower pace too.
    ("tests/chz/stdlib/net_connect_test.chz", "time.sleep_ms(20)"),
    // A FIFO read or write of one task is INSIDE its syscall when another writes to or closes the same
    // file, and nothing says so from outside. The sleeps order no result: an act that lands first
    // gives the same bytes or the same closed-file error.
    ("tests/chz/stdlib/io_file_test.chz", "time.sleep_ms(30)"),
    ("tests/chz/stdlib/io_file_test.chz", "time.sleep_ms(50)"),
    // The writer's own work: it widens the window in which a second, unlocked write would overlap.
    ("tests/chz/stdlib/log_level_test.chz", "time.sleep_ms(1)"),
    // `set_timeout` during a call that waits: the reader signals just before the call, and the sleep
    // is its time to get into the wait, which nothing can signal.
    (
        "tests/chz/stdlib/net_timeout_grid_test.chz",
        "time.sleep_ms(100)",
    ),
    // The sleep lets two tasks get into `wait_child` before a third ends the child, so the row covers
    // a kill during a wait. It orders no result: a kill that lands first gives the same codes. No
    // handshake can say "the other task is inside the wait".
    (
        "tests/chz/stdlib/process_control_test.chz",
        "time.sleep_ms(100)",
    ),
    // A cancel of a call that waits for a child. The 5 ms is a poll interval: the child tells that it
    // runs by a file. The 50 ms lets the call get from the child's start into its wait, which nothing
    // can signal; a fault that lands first must end the call and the child too.
    (
        "tests/chz/stdlib/process_control_test.chz",
        "time.sleep_ms(5)",
    ),
    (
        "tests/chz/stdlib/process_control_test.chz",
        "time.sleep_ms(50)",
    ),
    // `Token.run`: the 5000 ms IS the wait that must be cut. The 100 ms lets `f` get into its wait
    // before the cancel; a cancel that lands first gives the same `"cancelled"`.
    ("tests/chz/stdlib/cancel_test.chz", "time.sleep_ms(5000)"),
    ("tests/chz/stdlib/cancel_test.chz", "time.sleep_ms(100)"),
    // The sleep lets a read get into its wait before another task closes the response. It orders no
    // result: a close that lands first gives the same error.
    (
        "tests/chz/stdlib/request_stream_test.chz",
        "time.sleep_ms(50)",
    ),
    // The socket and `request.get` timeout grid: for a waiting form (`None` or no argument) the
    // peer acts after the sleep, so the call is seen to wait. It orders no result: a waiting call
    // succeeds whether the peer acts before or after it, and a polling form has no peer action.
    (
        "tests/chz/stdlib/net_timeout_grid_test.chz",
        "time.sleep_ms(200)",
    ),
    (
        "tests/chz/stdlib/net_timeout_grid_test.chz",
        "time.sleep_ms(300)",
    ),
    // M3.2: the sleep lets the print reach its GC door before the swap, so the row covers the race
    // it pins. It orders no result: the assertion accepts the print from either order, and a
    // handshake cannot signal from inside the print path, which runs no user code.
    ("tests/chz/spec/core_handle_test.chz", "time.sleep_ms(100)"),
    (
        "tests/chz/spec/rendezvous_channel_test.chz",
        "time.sleep_ms(150)",
    ),
    ("tests/chz/stdlib/cancel_test.chz", "time.sleep_ms(240)"),
    // phase 4 Part B, `tests/chz/stdlib/executor_std_test.chz`. The 500 ms is a running job's work:
    // it keeps the pool's one worker busy so the second Task is still QUEUED when `cancel()` lands
    // (a queued cancel is what the test pins; the running job is never cut and finishes with its
    // value). A handshake cannot say "the worker is mid-job and the job is still queued" -- the
    // pool's own API has no probe for it -- so the sleep is the only way to hold that state.
    // The 1 ms is a poll interval in the cooperative job's `while not tok.cancelled()` loop, the
    // same shape as `tests/chz/stdlib/task_cancel_test.chz` below: it orders nothing, and the loop
    // would exit on the next tick regardless.
    (
        "tests/chz/stdlib/executor_std_test.chz",
        "time.sleep_ms(500)",
    ),
    ("tests/chz/stdlib/executor_std_test.chz", "time.sleep_ms(1)"),
    // phase 4 Part B, `tests/chz/stdlib/task_cancel_test.chz`: the 1 ms is the poll interval of a
    // running cooperative job (`while not tok.cancelled()`), not a happens-before edge. The token
    // read is the ordering edge; the tick only decides how soon the loop sees it.
    ("tests/chz/stdlib/task_cancel_test.chz", "time.sleep_ms(1)"),
    (
        "tests/chz/stdlib/sleep_cancel_test.chz",
        "time.sleep_ms(3000)",
    ),
    (
        "tests/chz/stdlib/sleep_cancel_test.chz",
        "time.sleep_ms(200)",
    ),
    (
        "tests/chz/stdlib/sleep_cancel_test.chz",
        "time.sleep_ms(50)",
    ),
    // TICKET-147: the task being cancelled parks in this sleep; `started` orders the events.
    (
        "tests/chz/spec/cancel_join_and_defer_fault_test.chz",
        "time.sleep_ms(5000)",
    ),
    (
        "tests/chz/spec/cancel_join_and_defer_fault_test.chz",
        "time.sleep_ms(3000)",
    ),
    // TICKET-163: the sleep IS the measured quantity -- two `time.now_ms()` reads around it must
    // differ by at least its length. It orders no two events, so no handshake can replace it.
    ("tests/chz/stdlib/time_ms_test.chz", "time.sleep_ms(50)"),
    // TICKET-246: the sleep IS the wait under test -- a timed wait inside a box closure. The
    // `recv` beside it blocks until the `send` that follows the sleep, so the sleep orders nothing.
    ("tests/chz/suites/box_rules_test.chz", "time.sleep_ms(5)"),
    // M3.3: the sleep lets a guard waiter reach its wait before the guard holder's channel gets
    // its value; `held` orders the holder first, so the assert (30) holds at any timing.
    ("tests/chz/spec/shared_handle_test.chz", "time.sleep_ms(20)"),
    // M3.3 fix 1: the 80 ms holds a read while a writer and then a reader reach their waits; the
    // 30 ms lets the writer (signalled by `wsig`) reach its wait first. A holder that releases early
    // lets the writer in first too, so the asserts hold unless the writer is 30 ms late.
    ("tests/chz/spec/shared_handle_test.chz", "time.sleep_ms(80)"),
    ("tests/chz/spec/shared_handle_test.chz", "time.sleep_ms(30)"),
    // Go test/chan ports: the sleep stands for Go's `<-ticker` (a park) and `runtime.Gosched()` (a
    // yield). Chezzi has no yield and `sleep_ms(0)` returns at once, so the 1 ms park is what hands
    // the run permit to the spawned peer at one worker (without it nonblock's poll never lets the
    // receiver run inside its tries). It is a yield, not a guess at timing: its length orders
    // nothing, and select7's send completes whether or not the receiver parked first.
    ("tests/chz/go/nonblock_test.chz", "time.sleep_ms(1)"),
    ("tests/chz/go/select7_test.chz", "time.sleep_ms(1)"),
    // D1 and D2: the sleep lets the receiver or `wait` park before another task closes its
    // channel, so the row covers the wake of a parked waiter. It orders no result: a close that
    // lands first makes the recv or arm ready at once, with the same value. No handshake can say
    // "the other task is parked".
    (
        "tests/chz/spec/channel_closed_recv_test.chz",
        "time.sleep_ms(50)",
    ),
    (
        "tests/chz/spec/wait_closed_arm_test.chz",
        "time.sleep_ms(50)",
    ),
    // The wait guard: line 72 lets the `wait` park before the send (a send that lands first makes
    // the arm ready with the same value); line 172 asserts a window nothing may change across (no
    // job runs while the arm is off).
    ("tests/chz/spec/wait_guard_test.chz", "time.sleep_ms(20)"),
    // P2 Unit 2: the 60 ms spaces two writes INSIDE a 100 ms receive budget, so the server's second
    // read is fed after the first and the total budget still has to cut it with a 408. A handshake
    // cannot signal from inside the server's socket read, and the assertion holds however the two
    // writes are batched (both together still time out at the budget); it only fails when the
    // budget is per-read, which is the defect the test pins.
    ("tests/chz/stdlib/http_server_test.chz", "time.sleep_ms(60)"),
];

/// Every `path:line: text` under `tests/chz` that calls `time.sleep_ms(` and is not one of
/// [`CHZ_SLEEP_SITES`]. Skips a line whose trimmed form starts with `#` (a comment), the same way
/// [`no_chz_test_divides_two_wall_clock_samples`] does.
fn chz_sleep_sites() -> Vec<String> {
    let mut files = Vec::new();
    files_with_ext(Path::new("tests/chz"), "chz", &mut files);
    let mut found = Vec::new();
    for path in &files {
        let text =
            fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        let display = path.display().to_string();
        for (i, line) in text.lines().enumerate() {
            let code = line.trim();
            if code.starts_with('#') || !code.contains("time.sleep_ms(") {
                continue;
            }
            if CHZ_SLEEP_SITES
                .iter()
                .any(|(f, expr)| display.ends_with(f) && code.contains(expr))
            {
                continue;
            }
            found.push(format!("{display}:{}: {code}", i + 1));
        }
    }
    found
}

#[test]
fn no_new_chz_test_sleeps_to_order_two_events() {
    let bad = chz_sleep_sites();
    assert!(
        bad.is_empty(),
        "a tests/chz test that calls time.sleep_ms must not use it to order two events -- a sleep \
         used as a happens-before edge is a guess about scheduling (TICKET-060, DEC-050); use a \
         channel handshake instead, or list the site in CHZ_SLEEP_SITES in the same commit and say \
         why:\n{}",
        bad.join("\n")
    );
}

/// TICKET-050 named twelve tests it deliberately left on `CLOCK_READING_TESTS` for a follow-up
/// (TICKET-059) to convert. This pins that follow-up: red while any of the twelve is still listed,
/// green once each is converted and its name removed.
const TICKET_050_DEFERRED_TESTS: [&str; 12] = [
    "polymorphic_recursion_is_refused_in_bounded_time_by_growth_detection",
    "polymorphic_recursion_through_a_func_type_argument_is_refused_in_bounded_time",
    "over_memory_counts_jobs_queued_but_not_started",
    "connect_inside_an_executor_job_errs_instead_of_pinning_a_pool_worker",
    "stack_trace_reports_call_chain",
    "a_top_level_wait_timer_arm_loses_to_an_eager_job",
    "a_wait_timer_arm_in_a_native_callback_loses_to_a_sibling_value",
    "an_eager_wait_block_is_woken_by_its_arm_not_by_the_poll_timeout",
    "an_eager_wait_timer_arm_loses_to_a_sibling_value",
    "d4e_wake_parked_workers_from_true_sleep",
    "eager_send_blocked_on_a_full_channel_faults_when_the_channel_is_closed",
    "try_recv_drains_residue_after_blocking_recv_resumes",
];

#[test]
fn ticket_050_deferred_tests_have_left_the_wall_clock_allowlist() {
    let allowed: BTreeSet<String> = CLOCK_READING_TESTS
        .iter()
        .map(|s| String::from(*s))
        .collect();
    let still_listed: Vec<&str> = TICKET_050_DEFERRED_TESTS
        .iter()
        .copied()
        .filter(|name| allowed.contains(*name))
        .collect();
    assert!(
        still_listed.is_empty(),
        "TICKET-050 deferred these twelve tests to a follow-up (TICKET-059) instead of converting \
         them off a wall clock; they must be converted to a counted probe, a handshake, or an \
         event count and removed from CLOCK_READING_TESTS, not left on the allowlist \
         indefinitely.\nstill on CLOCK_READING_TESTS: {still_listed:?}"
    );
}

#[test]
fn no_new_rust_test_reads_a_wall_clock() {
    let found = clock_reading_tests();
    let allowed: BTreeSet<String> = CLOCK_READING_TESTS
        .iter()
        .map(|s| String::from(*s))
        .collect();
    let added: Vec<&String> = found.difference(&allowed).collect();
    let removed: Vec<&String> = allowed.difference(&found).collect();
    assert!(
        added.is_empty() && removed.is_empty(),
        "a Rust #[test] that measures elapsed wall-clock time must be listed in \
         CLOCK_READING_TESTS -- under CPU contention such a bound measures the machine, not the \
         code (TICKET-050). Count the work instead; if a clock really is the only measure, add \
         the name to the list in the same commit and say why. Converting a listed test to a \
         counted measure means deleting its entry in the same commit.\nreads a clock but is not \
         listed: {added:?}\nlisted but reads no clock: {removed:?}"
    );
}
