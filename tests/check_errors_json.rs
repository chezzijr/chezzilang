//! CLI-level diagnostic-shape tests for `chezzi check` resolve errors (the two diagnostic-quality
//! bugs). Drives the real `env!("CARGO_BIN_EXE_chezzi")` binary via `std::process::Command`, so it
//! verifies the end-to-end CLI contract (`--errors=json` JSON shape + plain-text rendering), not a
//! unit helper. These are diagnostic-only: the accept/reject decision is unchanged.

use std::path::PathBuf;
use std::process::Command;
#[path = "support/tmp_dir.rs"]
mod tmp_dir;

use tmp_dir::TmpDir;

/// Build the repro project: main.chz imports `deep`, and deep.chz has a bad `import ghost from
/// doesnotexist` on line 4. Returns the temp dir (keep alive) and the entry path.
fn missing_module_project() -> (TmpDir, PathBuf) {
    let t = TmpDir::new();
    let main = t.write("main.chz", "import deep\nfn main(): print(1)\n");
    t.write(
        "deep.chz",
        "# pad\n# pad\n# pad\nimport ghost from doesnotexist\nfn f(): print(1)\n",
    );
    (t, main)
}

#[test]
fn resolve_error_json_is_clean_and_attributed() {
    let (_t, main) = missing_module_project();
    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .args(["check", main.to_str().unwrap(), "--errors=json"])
        .output()
        .expect("run chezzi check --errors=json");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stdout = stdout.trim();

    // (a) Exactly one JSON object in the array. Cheap structural check without a JSON dep.
    assert!(
        stdout.starts_with('[') && stdout.ends_with(']'),
        "expected a JSON array, got: {stdout}"
    );
    assert_eq!(
        stdout.matches("{").count(),
        1,
        "expected exactly one error object, got: {stdout}"
    );

    // (b) The message names the importing module + the missing module.
    assert!(
        stdout.contains("in module 'deep': cannot find module 'doesnotexist'"),
        "message must name importer + missing module, got: {stdout}"
    );
    // (c) No doubled Display prefix embedded inside the JSON message.
    assert!(
        !stdout.contains("resolve error ("),
        "JSON message must not embed the `resolve error (...)` Display prefix, got: {stdout}"
    );
    // (d) Carries the line of the bad import (line 4 in deep.chz).
    assert!(
        stdout.contains("\"line\":4"),
        "must carry line 4, got: {stdout}"
    );
    // (e) `severity` is on EVERY object a consumer can receive, the fatal path included — a key
    // that appears only on type errors would be worse than no key at all.
    assert!(
        stdout.contains("\"severity\":\"error\""),
        "fatal JSON must carry the same severity key as a type error, got: {stdout}"
    );
}

#[test]
fn resolve_error_plaintext_unchanged_and_attributed() {
    let (_t, main) = missing_module_project();
    let deep = main.parent().unwrap().join("deep.chz");
    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .args(["check", main.to_str().unwrap()])
        .output()
        .expect("run chezzi check");
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stderr = stderr.trim_end();

    // Plain-text keeps the `resolve error (...):` Display prefix, now naming the FILE the error is
    // actually in (`deep.chz`, where the bad import lives) rather than the historical bare
    // `line N, col M` — a resolve error is attributed to its owning module just like a type error.
    let expected_prefix = format!("resolve error ({}:4:1):", deep.display());
    assert!(
        stderr.starts_with(&expected_prefix),
        "plain text must keep the Display prefix and name deep.chz, got: {stderr}"
    );
    assert!(
        stderr.contains("in module 'deep': cannot find module 'doesnotexist'"),
        "plain text must name importer + missing module, got: {stderr}"
    );
}

/// TICKET-044: an annotated `let` with a non-Hashable Map key/Set element must report the mistake
/// once, not twice, in both `--errors=json` and plain text.
#[test]
fn annotated_let_reports_one_diagnostic_per_mistake() {
    let t = TmpDir::new();
    let path = t.write("dup.chz", "m: Map[float, str] = {}\n");

    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .args(["check", path.to_str().unwrap(), "--errors=json"])
        .output()
        .expect("run chezzi check --errors=json");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stdout = stdout.trim();
    assert_eq!(
        stdout.matches("\"message\":").count(),
        1,
        "expected exactly one message, got: {stdout}"
    );
    assert!(
        stdout.contains("Map key type must implement Hashable"),
        "got: {stdout}"
    );

    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .args(["check", path.to_str().unwrap()])
        .output()
        .expect("run chezzi check");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("chezzi: 1 type error"), "got: {stderr}");
}

/// A LEX error carries a real COLUMN through the resolver seam, in JSON and in plain text alike
/// (`docs/contributing/gaps.md` M24-7). The seam used to hardcode `col: 1`, so the LSP squiggle and the JSON
/// both landed on the start of the line rather than on the offending character.
#[test]
fn lex_error_carries_a_real_column() {
    let t = TmpDir::new();
    // Line 2 is `y := 0x` — the malformed literal starts at column 6 (`y`1 ` `2 `:`3 `=`4 ` `5 `0`6).
    let main = t.write("main.chz", "x := 1\ny := 0x\n");

    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .args(["check", main.to_str().unwrap(), "--errors=json"])
        .output()
        .expect("run chezzi check --errors=json");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stdout = stdout.trim();
    assert!(
        stdout.contains("\"line\":2") && stdout.contains("\"col\":6"),
        "lex error JSON must carry the offending char's line AND column, got: {stdout}"
    );

    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .args(["check", main.to_str().unwrap()])
        .output()
        .expect("run chezzi check");
    let stderr = String::from_utf8_lossy(&out.stderr);
    // The position is rendered ONCE, by the caller, from the span the seam now carries — the inner
    // `LexError::Display` prefix would only stutter it (the interpolation seam strips it too). It now
    // also names the file the lex error is in (the entry itself, single-file here).
    let expected = format!(
        "resolve error ({}:2:6): lex error: empty hexadecimal literal",
        main.display()
    );
    assert!(
        stderr.contains(&expected),
        "plain text must render both axes exactly once and name the file, got: {stderr}"
    );
}

/// Crash-safety regression: a valid but very long left-associative binary chain or postfix chain
/// used to build an AST deep enough to overflow the recursive front-end walkers → host stack
/// overflow (SIGABRT, exit code None). The `MAX_AST_DEPTH` parser cap + the dedicated front-end
/// stack turn that into either a clean parse diagnostic (over the cap) or a normal run (under it) —
/// NEVER a signal kill. Drives the real binary end-to-end (a parser unit test cannot observe the
/// process abort). See docs/contributing/bug-discovery.md (post-parse walker depth axis).
#[test]
fn deep_chains_never_signal_crash_the_host() {
    let t = TmpDir::new();
    let over_cap = chezzi::parser::MAX_AST_DEPTH + 100;

    // (a) An over-cap `1+1+…` chain (the original repro was 6000 terms, which the raised
    // `MAX_AST_DEPTH` now legitimately accepts): `check` must exit with a code (a clean diagnostic),
    // never be killed by a signal (SIGABRT → code() == None).
    let big_add = format!("x := 1{}\n", "+1".repeat(over_cap));
    let f = t.write("big_add.chz", &big_add);
    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .args(["check", f.to_str().unwrap()])
        .output()
        .expect("run chezzi check");
    assert!(
        out.status.code().is_some(),
        "deep + chain must not signal-crash the host (got signal kill, no exit code)"
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("too deeply"),
        "over-cap chain should be a clean 'too deeply' diagnostic"
    );

    // (b) Same for a deep postfix field chain and via `run` (compiler + VM path).
    let big_field = format!("x := a{}\n", ".f".repeat(over_cap));
    let f2 = t.write("big_field.chz", &big_field);
    let out2 = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .args(["run", f2.to_str().unwrap()])
        .output()
        .expect("run chezzi run");
    assert!(
        out2.status.code().is_some(),
        "deep postfix chain via `run` must not signal-crash the host"
    );

    // (c) A chain UNDER the cap runs and prints the right value (no over-rejection).
    let ok = format!("print(1{})\n", "+1".repeat(400));
    let f3 = t.write("ok_add.chz", &ok);
    let out3 = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .args(["run", f3.to_str().unwrap()])
        .output()
        .expect("run chezzi run");
    assert!(out3.status.success(), "under-cap chain must run cleanly");
    assert_eq!(String::from_utf8_lossy(&out3.stdout).trim(), "401");
}

/// **THE MARGIN ORACLE.** `deep_chains_never_signal_crash_the_host` (above) proves the guard fires;
/// this proves the guard fires *early enough*. It builds the WORST program the parser now accepts —
/// `parser::MAX_DEPTH` recursion and `parser::MAX_AST_DEPTH` fold depth spent together, in the shape
/// that composes them (`f(g(inner) + 1 …)`, where the folds land on top of the descent) — and drives
/// `ast`, `check` and `run` over it. It is the only thing that exercises `MAX_DEPTH`, `MAX_AST_DEPTH`,
/// `FRONTEND_STACK_BYTES`, `VM_STACK_BYTES` and W7-50's `cmd_ast` stack hop together, end to end, in
/// the DEBUG profile whose frames bind. A regression here is a host abort (`code() == None`), which
/// is why the assertion is on `status.code()` and not on the output.
///
/// Measured margin at the shipped constants: this program is ~16 000 AST nodes deep; debug
/// `chezzi run` (the 384 MiB `VM_STACK_BYTES` worker — the smaller of the two big stacks) survives
/// 33 000 and aborts at 33 500, so the margin is ~2.06×.
///
/// **Cost note — what was traded.** `chezzi ast`'s `{:#?}` render is worse than quadratic in depth
/// (measured, debug: 200 nodes 2.2 s, 400 nodes 17 s, 800 nodes > 90 s), so the `ast` arm runs on a
/// ~200-node chain with stdout to `Stdio::null()`, while `check` and `run` — the arms that actually
/// carry the deep desugar/checker/compiler walks, and the ones whose stack the constants are sized
/// against — keep the full accepted depth. Full-depth `ast` would take hours; this keeps the whole
/// test a few seconds. The `ast` arm is therefore a smoke check that `cmd_ast`'s front-end stack hop
/// is wired, not a depth test: the depth at which `ast` becomes a stack hazard is unreachable in any
/// tolerable wall-clock, which is why W7-50 classified it a LATENT crash path, not a live one.
#[test]
fn worst_accepted_nesting_never_signal_crashes() {
    // Each level adds 1 `Call` (`f(`) + 1 `Call` (`g(`) + `folds` `Binary` nodes to the deepest
    // root-to-leaf path, and the folds are parsed AFTER the descent — the composition an ambient
    // depth counter cannot see. `lv` is chosen to land just under `MAX_AST_DEPTH`.
    let folds = 98usize;
    let per_level = folds + 2;
    let deepest = |lv: usize| {
        let mut s = String::from("0");
        for _ in 0..lv {
            s = format!("f(g({s}){})", "+1".repeat(folds));
        }
        format!(
            "fn f(a: int) -> int {{\n    return a\n}}\nfn g(a: int) -> int {{\n    return a\n}}\nprint({s})\n"
        )
    };
    // Bisect the largest level count the binary actually accepts, so the fixture cannot silently go
    // shallow when a constant moves.
    let t = TmpDir::new();
    let accepted = |lv: usize| {
        let f = t.write("probe.chz", &deepest(lv));
        let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
            .args(["check", f.to_str().unwrap()])
            .output()
            .expect("run chezzi check");
        assert!(
            out.status.code().is_some(),
            "chezzi check must not signal-crash at lv={lv}"
        );
        !String::from_utf8_lossy(&out.stderr).contains("too deeply")
    };
    let mut lo = 1usize;
    let mut hi = chezzi::parser::MAX_AST_DEPTH / per_level + 20;
    assert!(!accepted(hi), "no fold-depth boundary below lv={hi}");
    while lo + 1 < hi {
        let mid = lo + (hi - lo) / 2;
        if accepted(mid) { lo = mid } else { hi = mid }
    }
    let lv = lo;
    assert!(
        lv * per_level > chezzi::parser::MAX_AST_DEPTH / 2,
        "worst accepted AST is only ~{} nodes deep — the fixture went shallow, not the parser",
        lv * per_level
    );

    let src = deepest(lv);
    let f = t.write("worst.chz", &src);
    let path = f.to_str().unwrap();

    // `ast` on a ~200-node chain (see the cost note above), stdout discarded.
    let shallow = t.write(
        "worst_shallow.chz",
        &format!("x := 1{}\n", "+1".repeat(200)),
    );
    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .args(["ast", shallow.to_str().unwrap()])
        .stdout(std::process::Stdio::null())
        .output()
        .expect("run chezzi ast");
    assert!(
        out.status.code().is_some(),
        "chezzi ast on a deep AST must not signal-crash the host"
    );

    for cmd in ["check", "run"] {
        let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
            .args([cmd, path])
            .output()
            .unwrap_or_else(|e| panic!("run chezzi {cmd}: {e}"));
        assert!(
            out.status.code().is_some(),
            "chezzi {cmd} on the worst accepted nesting (lv={lv}, ~{} nodes deep) must not \
             signal-crash the host — lower parser::MAX_AST_DEPTH",
            lv * per_level
        );
        assert!(
            out.status.success(),
            "chezzi {cmd} on the worst accepted nesting must succeed, got {:?}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

/// One level of `"{ <deep> }".len()` nesting, the shape whose budgets used to compose.
///
/// `quote` must DIFFER per level: the fragment text is spliced back into a literal of the enclosing
/// level, so reusing a delimiter fails to lex at level 3. Four styles nest four levels unescaped.
/// The `k` paren wraps go OUTSIDE the closing quote on purpose — that is what makes the enclosing
/// parser and the fragment parser each spend a budget of their own. And every value stays `int`
/// (hence `.len()` after each literal, and `+1` folds), because a type error short-circuits before
/// the walk that used to abort.
fn interp_layer(inner: &str, quote: &str, k: usize, folds: usize) -> String {
    let mut s = format!("{quote}{{ {inner}{} }}{quote}.len()", "+1".repeat(folds));
    for _ in 0..k {
        s = format!("({s}{})", "+1".repeat(499));
    }
    s
}

fn interp_nest(levels: usize, k: usize, folds: usize) -> String {
    const QUOTES: [&str; 4] = ["\"", "'", "\"\"\"", "'''"];
    let mut s = String::from("1");
    for i in 0..levels {
        s = interp_layer(&s, QUOTES[i % 4], k, folds);
    }
    format!("print({s})\n")
}

/// **THE COMPOSED-BUDGET REGRESSION** (W7-50 task 3b). `parser::MAX_AST_DEPTH` is enforced by the
/// `Parser` that builds a tree, and an interpolated `{…}` fragment was built by a *second* `Parser`
/// whose counters started at zero — so the budgets composed and the bound was per-parse, not
/// global. Since TICKET-252 a hole is parsed by the SAME `Parser` (its counters carry on), and
/// `desugar::Walker::walk_expr` bounds the finished tree as the backstop.
///
/// **Pre-fix observation (`e1137096`), recorded so this test's detection is not a guess:** debug
/// `chezzi run` on the three-level fixture below exited 134 with
/// `thread '<unknown>' has overflowed its stack / fatal runtime error: stack overflow, aborting` —
/// an uncatchable host abort on a program that `chezzi check` accepted (rc 0). Release did not abort
/// but accepted ~46 000 nodes against a ~33 100-node walker cliff. So arm (b) fails pre-fix in BOTH
/// profiles: `code() == None` in debug, a missing diagnostic in release. Driven through the real
/// binary in a subprocess so a regression is an assertion failure instead of killing the test run.
///
/// This cannot be a `tests/chz/` test: `recover` catches runtime faults, and this refusal is a
/// compile-time resolve error — and a host SIGABRT is not observable from inside the program at all.
#[test]
fn composed_interp_depth_is_bounded_globally() {
    let t = TmpDir::new();
    let cap = chezzi::parser::MAX_AST_DEPTH;

    // (a0) THE TIGHT one, and a FIXED number on purpose. A cap-relative fixture cannot see a
    // narrowing narrower than its own slack, so it would miss exactly the regression this arm
    // exists for: charging an interpolation level twice cost ~2 nodes and pushed a lone
    // `x := "{ 1+1×N }".len()` — inside the parser's own flat ceiling of 15 997 — over the cap.
    //
    // Re-pinned by TICKET-252 from 15 996 to 15 993. A hole now parses on the SAME parser and
    // costs one depth level, like a parenthesis; the old number was an under-count (a hole
    // accepted a deeper chain than the same chain in parentheses). Last folds count that builds,
    // measured with `chezzi check` on both binaries:
    //
    //   shape                    before TICKET-252   since TICKET-252
    //   x := 1+1..                    15 997              15 997
    //   x := (1+1..)                  15 995              15 995
    //   x := "{1+1..}"                15 998              15 995
    //   x := "{1+1..}".len()          15 996              15 993
    //
    // 15 993 must keep building. 15 996 must stay refused: a depth discount per hole would let
    // nested holes, which recurse on one Rust stack, spend more than the one shared budget.
    let lone_check = |folds: usize| {
        let lone = t.write(
            "interp_lone.chz",
            "x := \"{ 1{} }\".len()\n"
                .replace("{}", &"+1".repeat(folds))
                .as_str(),
        );
        Command::new(env!("CARGO_BIN_EXE_chezzi"))
            .args(["check", lone.to_str().unwrap()])
            .output()
            .expect("run chezzi check")
    };
    let out = lone_check(15_993);
    assert!(
        out.status.success(),
        "a LONE 15 993-fold interpolation fragment must still build — the composed bound is \
         charging an interpolation level more than a parenthesis costs: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = lone_check(15_996);
    assert!(
        out.status.code() == Some(1) && String::from_utf8_lossy(&out.stderr).contains("too deeply"),
        "a LONE 15 996-fold interpolation fragment must be refused with a depth diagnostic — a \
         hole is spending less of the shared budget than a parenthesis, got {:?}",
        out.status
    );

    // (a) NO OVER-REJECTION, near the boundary: one level, ~cap−95 nodes deep, still runs. The
    // fragment holds `1 +1×folds` (value `folds + 1`), the literal stringifies it, `.len()` is its
    // digit count, and the single paren wrap adds 499 more.
    let folds = cap - 600;
    let deep_ok = t.write("interp_ok.chz", &interp_nest(1, 1, folds));
    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .args(["run", deep_ok.to_str().unwrap()])
        .output()
        .expect("run chezzi run");
    assert!(
        out.status.success(),
        "a one-level interpolation ~{} nodes deep must still run — the composed bound has narrowed \
         a single-parse program: {}",
        folds + 502,
        String::from_utf8_lossy(&out.stderr)
    );
    let expect = (folds + 1).to_string().len() + 499;
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        expect.to_string(),
        "…and must still compute the right value"
    );

    // (b) THE REGRESSION: three levels, each tuned just under the cap on its own
    // (`folds + k*499 = 15 485`), so ONLY composition can reject it. Must be a clean diagnostic —
    // never a signal kill, never an accept.
    let f = t.write("interp_deep.chz", &interp_nest(3, 15, 8_000));
    for cmd in ["check", "run"] {
        let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
            .args([cmd, f.to_str().unwrap()])
            .output()
            .unwrap_or_else(|e| panic!("run chezzi {cmd}: {e}"));
        assert!(
            out.status.code().is_some(),
            "chezzi {cmd} on three composed interpolation levels signal-crashed the host — the \
             composed AST-depth bound is gone"
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success() && stderr.contains("too deeply"),
            "chezzi {cmd} must refuse three composed levels with a depth diagnostic, got {:?}: \
             {stderr}",
            out.status
        );
        // Diagnostic quality: the enclosing context consumed the budget, so a bare "too deeply"
        // pointing inside a fragment would leave the user with no idea why.
        assert!(
            stderr.contains("interpolated") && stderr.contains(&cap.to_string()),
            "the diagnostic must name the interpolation and the limit, got: {stderr}"
        );
    }

    // (c) THE FORMER RESIDUAL, pinned at the only invariant that must always hold. A default
    // argument spliced in on desugar's SECOND pass was never walked, so a well-formed interpolated
    // literal inside one reached the checker and compiler un-converted and doubled the reachable
    // depth to ~31 986 nodes — ~1.03× the measured ~33 100-node cliff. W7-51 closed it (a
    // non-literal default is now a provider, never spliced), so this does not assert a refusal.
    // What it asserts is the line that must never be crossed: it may be
    // accepted, it may be refused, it must NEVER signal-crash the host. See
    // `desugar::Walker::walk_expr`'s residual note and `docs/contributing/gaps.md` W7-50.
    let f = 15_990;
    let splice = t.write(
        "interp_default_splice.chz",
        &format!(
            "fn g(a: int = \"{{ 1{f1} }}\".len()) -> int {{\n    return a\n}}\n\n\
             fn h(b: int = g()) -> int {{\n    return b\n}}\n\n\
             x := h(){f2}\nprint(x)\n",
            f1 = "+1".repeat(f),
            f2 = "+1".repeat(f),
        ),
    );
    for cmd in ["check", "run"] {
        let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
            .args([cmd, splice.to_str().unwrap()])
            .output()
            .unwrap_or_else(|e| panic!("run chezzi {cmd}: {e}"));
        assert!(
            out.status.code().is_some(),
            "chezzi {cmd} signal-crashed on the pass-2 default-splice seam — that residual went \
             from latent to LIVE; see desugar::Walker::walk_expr"
        );
    }
}

/// The severity channel is additive: a clean file's verdict, exit code, and empty JSON array are
/// unchanged, and a real type error's plain-text message/count line are unchanged (it additionally
/// now names its file — task A3 — but the message body and the trailing count are still there
/// byte-for-byte) while JSON gains a `severity` key (and, since A3, `file`/`end_line`/`end_col`). (No
/// rule emits a warning yet — this pins the cases the channel must not have regressed.)
#[test]
fn severity_key_is_additive_and_the_clean_case_is_unchanged() {
    let t = TmpDir::new();
    let clean = t.write("clean.chz", "x := 1\nprint(x)\n");
    let bad = t.write("bad.chz", "x: int = \"s\"\nprint(x)\n");

    let run = |path: &std::path::Path, json: bool| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_chezzi"));
        cmd.args(["check", path.to_str().unwrap()]);
        if json {
            cmd.arg("--errors=json");
        }
        cmd.output().expect("run chezzi check")
    };

    let out = run(&clean, false);
    assert!(out.status.success(), "clean file must exit 0");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "ok: no type errors"
    );

    let out = run(&clean, true);
    assert!(
        out.status.success(),
        "clean file must exit 0 under --errors=json"
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "[]");

    let out = run(&bad, false);
    assert!(!out.status.success(), "type error must exit non-zero");
    let stderr = String::from_utf8_lossy(&out.stderr);
    // Plain-text now names the file too (`CheckError::render`, not the bare `Display`) — additive to
    // the message content and count line, which stay byte-identical.
    let expected_prefix = format!("type error ({}:1:10):", bad.display());
    assert!(
        stderr.contains(&expected_prefix) && stderr.contains("chezzi: 1 type error"),
        "plain-text rendering must name the file, got: {stderr}"
    );

    let out = run(&bad, true);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stdout = stdout.trim();
    // `file` first (checked via `starts_with`, without pinning the exact canonicalized path text —
    // `fs::canonicalize` may not be byte-identical to the literal temp path on every platform), then
    // the fixed key order `line, col, end_line, end_col, severity, message` with their exact values —
    // `x: int = "s"` puts the error at col 10 (the opening quote); the literal `"s"` is three chars
    // wide, so `end_col` is 10 + 3 = 13.
    assert!(
        stdout.starts_with("[{\"file\":\""),
        "file key must be first, got: {stdout}"
    );
    assert!(
        stdout.contains("\"line\":1,\"col\":10,\"end_line\":1,\"end_col\":13,\"severity\":\"error\",\"message\":\""),
        "JSON must gain file/end_line/end_col keys in the documented order, got: {stdout}"
    );
    assert!(stdout.ends_with("}]"), "got: {stdout}");
}

/// TICKET-254: a mutating call on a temporary copy is a WARNING — `"severity":"warning"` in
/// `--errors=json`, and `check` still exits 0. (M3.3 deleted the TICKET-089 box-read row: a write
/// to `s.get()` lands in the box.)
#[test]
fn temporary_copy_warning_is_a_warning_in_json_and_check_still_exits_zero() {
    let t = TmpDir::new();
    let src = t.write(
        "lost.chz",
        "xs: List[int] = []
xs.copy().push(1)
",
    );
    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .args(["check", src.to_str().unwrap(), "--errors=json"])
        .output()
        .expect("run chezzi check");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "a warning must not fail check, got: {stdout}"
    );
    assert!(stdout.contains("\"severity\":\"warning\""), "got: {stdout}");
    assert!(stdout.contains("temporary copy"), "got: {stdout}");
}

/// TICKET-090: a local binding that is never read is a WARNING — `"severity":"warning"` in
/// `--errors=json`'s FIRST stdout line (ahead of the program's own output), and `run` still executes
/// and exits 0. The ticket's flagship shape: the `:=` typo shadows the outer accumulator every
/// iteration and still prints `0` at rc=0.
#[test]
fn unused_local_warning_is_a_warning_in_json_and_run_still_prints_zero() {
    let t = TmpDir::new();
    let src = t.write(
        "total.chz",
        "fn total(xs: List[int]) -> int {\n    total := 0\n    for x in xs {\n        total := total + x\n    }\n    return total\n}\nprint(total([1,2,3]))\n",
    );
    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .args(["run", "--errors=json", src.to_str().unwrap()])
        .output()
        .expect("run chezzi run");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "a warning must not fail run, got: {stdout}"
    );
    let mut lines = stdout.lines();
    let first = lines.next().unwrap_or_default();
    assert!(first.contains("\"severity\":\"warning\""), "got: {stdout}");
    assert!(first.contains("unused variable 'total'"), "got: {stdout}");
    assert_eq!(lines.next(), Some("0"), "got: {stdout}");
}

/// TICKET-007 criterion 9 (+ 11, plain-text half): a method typo prints the source line, a caret
/// row and a `help:` line in plain text, and a `"help"` key after `"message"` under
/// `--errors=json`.
#[test]
fn near_miss_help_is_emitted() {
    let t = TmpDir::new();
    let bad = t.write("bad.chz", "xs := [1, 2, 3]\nxs.lenn()\n");

    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .args(["check", bad.to_str().unwrap()])
        .output()
        .expect("run chezzi check");
    assert!(!out.status.success(), "method typo must exit non-zero");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("has no method 'lenn'"), "got: {stderr}");
    assert!(
        stderr.lines().any(|l| l.contains("2 | xs.lenn()")),
        "got: {stderr}"
    );
    assert!(
        stderr.lines().any(|l| l.trim_end().ends_with('^')),
        "got: {stderr}"
    );
    assert!(
        stderr.contains("help: did you mean 'len'?"),
        "got: {stderr}"
    );

    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .args(["check", bad.to_str().unwrap(), "--errors=json"])
        .output()
        .expect("run chezzi check --errors=json");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stdout = stdout.trim();
    assert!(
        stdout.contains(
            "\"message\":\"type List[int] has no method 'lenn'\",\"help\":\"did you mean 'len'?\""
        ),
        "help key must follow message, got: {stdout}"
    );
}

/// An `else` block that gives a value points at `??`. A `!E` call has no value, so it gets no hint.
#[test]
fn else_block_that_falls_through_points_at_the_default_operator() {
    let t = TmpDir::new();
    let check = |src: &str| {
        let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
            .args(["check", t.write("bad.chz", src).to_str().unwrap()])
            .output()
            .expect("run chezzi check");
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(stderr.contains("else block must leave"), "got: {stderr}");
        stderr
    };
    let help = "help: for a default value, write `value ?? default`";
    let value = check("fn g() -> int? {\n    return None\n}\nx := g() else { 0 }\nprint(x)\n");
    assert!(value.contains(help), "got: {value}");
    let unit = check("fn g() -> ! {\n    return !\"bad\"\n}\ng() else e {\n    print(e)\n}\n");
    assert!(!unit.contains("help:"), "got: {unit}");
}

/// ONE diagnostic, ONE stream. Under `--errors=json` a checker diagnostic must be rendered exactly
/// once, and the JSON document must appear on exactly one stream — `check` puts its single array on
/// stdout, `run` likewise, folding its warnings into that SAME stdout array rather than rendering
/// them a second time as plain text on stderr. This fixture carries an error and no warning, so its
/// assertions below are unaffected by that fold; what they pin is that neither command emits a
/// second JSON document on stderr.
#[test]
fn errors_json_emits_one_document_on_one_stream() {
    let t = TmpDir::new();
    let bad = t.write("bad.chz", "x: int = \"s\"\nprint(x)\n");

    for sub in ["check", "run"] {
        let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
            // Flags go BEFORE the path: for `run`, anything after it is passed to the program.
            .args([sub, "--errors=json", bad.to_str().unwrap()])
            .output()
            .expect("run chezzi");
        assert!(
            !out.status.success(),
            "{sub}: type error must exit non-zero"
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            stdout.matches("\"severity\":").count(),
            1,
            "{sub}: stdout must carry the diagnostic exactly once, got: {stdout}"
        );
        assert!(
            !stderr.contains("\"severity\":"),
            "{sub}: stderr must not carry a second JSON document, got: {stderr}"
        );
    }
}

/// **W8-15/W8-17(a) — cross-module.** The exact repro from `docs/contributing/gaps.md`: a two-module graph where
/// the entry only *imports* the module with the actual type error. Before this fix, `line`/`col` were
/// `core/badmod.chz`'s coordinates with no `file` key at all — a consumer had no way to know that, so
/// an LSP would underline `app.chz:1:10` (the `import` line) in the WRONG file. `file` must name the
/// owning module (`core/badmod.chz`), never the entry (`app.chz`).
#[test]
fn cross_module_json_names_the_owning_file_not_the_entry() {
    let t = TmpDir::new();
    let app = t.write("app.chz", "import core.badmod as _\nfn main(): print(1)\n");
    let badmod = t.write("core/badmod.chz", "y: int = \"oops\"\n");

    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .args(["check", app.to_str().unwrap(), "--errors=json"])
        .output()
        .expect("run chezzi check --errors=json");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stdout = stdout.trim();

    let expected = format!(
        "\"file\":\"{}\",\"line\":1,\"col\":10,\"end_line\":1,\"end_col\":16,",
        badmod.display()
    );
    assert!(
        stdout.contains(&expected),
        "must carry badmod.chz's own file/line/col/end range, got: {stdout}"
    );
    assert!(
        !stdout.contains("app.chz\""),
        "file must name the module the error is IN, not the entry that merely imports it, got: {stdout}"
    );
    assert!(
        stdout.contains("in module 'core.badmod': cannot assign str to variable of type int"),
        "got: {stdout}"
    );
}

/// **W8-15/W8-17(a) — same-file.** A single-module program (no imports): `file` names the entry
/// itself. The additive-JSON control case for the cross-module test above.
#[test]
fn same_file_json_names_the_entry() {
    let t = TmpDir::new();
    let bad = t.write("bad.chz", "x: int = \"s\"\nprint(x)\n");

    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .args(["check", bad.to_str().unwrap(), "--errors=json"])
        .output()
        .expect("run chezzi check --errors=json");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stdout = stdout.trim();

    let expected = format!("\"file\":\"{}\",", bad.display());
    assert!(
        stdout.starts_with(&format!("[{{{expected}")),
        "single-file check must name the entry as `file`, got: {stdout}"
    );
}

/// **W8-15(b) — the end-range oracle.** Pins the exact `end_col` integer for a KNOWN identifier at a
/// KNOWN column, so an off-by-one in the `word_end_col(...) + 1` conversion (0-based scanner, 1-based
/// JSON) cannot ship silently. Fixture matches `src/editor/mod.rs`'s own `diag_type_error_pos` unit
/// test byte-for-byte (`"a := 1\nb := zzz\n"`, undefined `zzz` at 1-based line 2 col 6): that test
/// pins the LSP's 0-based `end_col` at 8, so the 1-based JSON value must be exactly 9.
#[test]
fn end_range_pins_the_exact_word_end_column() {
    let t = TmpDir::new();
    let f = t.write("undef.chz", "a := 1\nb := zzz\n");

    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .args(["check", f.to_str().unwrap(), "--errors=json"])
        .output()
        .expect("run chezzi check --errors=json");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stdout = stdout.trim();

    assert!(
        stdout.contains("\"line\":2,\"col\":6,\"end_line\":2,\"end_col\":9,"),
        "must pin the exact end-of-identifier column for `zzz` (0-based word_end_col 8, +1 for \
         1-based JSON = 9), got: {stdout}"
    );
}

/// **The doubled-prefix bug.** A parse error used to stutter its own position: JSON's `message`
/// embedded `ParseError`'s OWN `parse error (line N, col M): ` prefix (`e.to_string()`, not
/// `e.message`), and plain text showed the position twice (`resolve error (line 1, col 4): parse
/// error (line 1, col 4): ...`). `fn : pass` triggers "expected identifier, found ':'" at the
/// function's missing name (`f`1 `n`2 ` `3 `:`4 — col 4). (`fn (` is a closure literal since
/// TICKET-241, so the input has no parameter list.)
#[test]
fn parse_error_message_is_not_doubled() {
    let t = TmpDir::new();
    let p = t.write("p.chz", "fn : pass\n");

    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .args(["check", p.to_str().unwrap(), "--errors=json"])
        .output()
        .expect("run chezzi check --errors=json");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stdout = stdout.trim();
    assert!(
        stdout.contains("\"message\":\"expected identifier, found ':'\""),
        "JSON message must be the clean parser message with no embedded `parse error (...)` prefix, \
         got: {stdout}"
    );

    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .args(["check", p.to_str().unwrap()])
        .output()
        .expect("run chezzi check");
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stderr = stderr.trim_end();
    let expected = format!(
        "resolve error ({}:1:4): expected identifier, found ':'",
        p.display()
    );
    let first_line = stderr.lines().next().unwrap_or_default();
    assert_eq!(
        first_line, expected,
        "plain text must render the position exactly once, got: {stderr}"
    );
    assert!(
        stderr.lines().any(|l| l == "1 | fn : pass"),
        "plain text must render the caret gutter's source echo, got: {stderr}"
    );
}

/// W8-17 — the member-miss JSON span's WIDTH covers the member name, not just its start column.
/// `lenn` is 4 chars starting at 1-based col 10, so `end_col` must be 14.
#[test]
fn member_miss_json_spans_the_member_name() {
    let t = TmpDir::new();
    let p = t.write("m.chz", "xs := [1, 2, 3]\nprint(xs.lenn())\n");
    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .args(["check", p.to_str().unwrap(), "--errors=json"])
        .output()
        .expect("run chezzi check --errors=json");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stdout = stdout.trim();

    assert!(
        stdout.contains("\"line\":2,\"col\":10,\"end_line\":2,\"end_col\":14"),
        "span must cover 'lenn' (col 10..14), got: {stdout}"
    );
    assert!(
        stdout.contains("\"help\":\"did you mean 'len'?\""),
        "help must still suggest 'len', got: {stdout}"
    );
}

/// TICKET-079: a fatal resolve/lex error (`report_fatal`) renders as a bare one-line message with
/// no `|`-gutter source echo, unlike a type error which goes through `render_diag` +
/// `lexer::render_snippet`. An unclosed `[` should show the caret snippet the type-error path
/// already has.
#[test]
fn resolve_error_plaintext_shows_caret_snippet() {
    let t = TmpDir::new();
    let p = t.write("v1.chz", "xs := [1, 2, 3\nprint(xs)\n");
    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .args(["check", p.to_str().unwrap()])
        .output()
        .expect("run chezzi check");
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stderr = stderr.trim_end();

    assert!(
        stderr.contains("\n  |\n") || stderr.contains("|\n1 |"),
        "resolve error must render a caret gutter like a type error does, got: {stderr}"
    );
}

/// TICKET-079: an unclosed `[` must span its OPENER, not the token where the parser gave up.
#[test]
fn unclosed_bracket_points_at_the_opener() {
    let t = TmpDir::new();
    let p = t.write("v1.chz", "xs := [1, 2, 3\nprint(xs)\n");

    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .args(["check", p.to_str().unwrap()])
        .output()
        .expect("run chezzi check");
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stderr = stderr.trim_end();
    let first_line = stderr.lines().next().unwrap_or_default();
    assert!(
        first_line.ends_with(":1:7): '[' was never closed"),
        "first line must span the opener at 1:7, got: {stderr}"
    );
    assert!(
        stderr.lines().any(|l| l == "1 | xs := [1, 2, 3"),
        "must echo the opener's source line, got: {stderr}"
    );

    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .args(["check", p.to_str().unwrap(), "--errors=json"])
        .output()
        .expect("run chezzi check --errors=json");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stdout = stdout.trim();
    assert!(
        stdout.contains("\"line\":1,\"col\":7,\"end_line\":1,\"end_col\":8"),
        "json span must cover the opener, got: {stdout}"
    );
    assert!(
        stdout.contains("\"message\":\"'[' was never closed\""),
        "json message must name the opener, got: {stdout}"
    );
}

/// TICKET-079: a `(` that IS closed later must keep the ordinary `expected ')'` message — the
/// forward scan must not let a missing comma masquerade as an unclosed opener.
#[test]
fn a_closed_paren_keeps_the_expected_message() {
    let t = TmpDir::new();
    let p = t.write("v2.chz", "fn main() {\n    print(1 2)\n}\n");

    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .args(["check", p.to_str().unwrap()])
        .output()
        .expect("run chezzi check");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("expected ')', found integer 2"),
        "got: {stderr}"
    );
    assert!(
        !stderr.contains("was never closed"),
        "a closed paren must not be reported as unclosed, got: {stderr}"
    );
}

/// TICKET-079/TICKET-080 (b): the `unknown type` JSON span covers the type name, columns 4-9
/// for `Strng` in `x: Strng = "a"`, not column 1.
#[test]
fn unknown_type_json_spans_the_type_name() {
    let t = TmpDir::new();
    let p = t.write("t1.chz", "x: Strng = \"a\"\n");
    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .args(["check", p.to_str().unwrap(), "--errors=json"])
        .output()
        .expect("run chezzi check --errors=json");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stdout = stdout.trim();
    assert!(
        stdout.contains("\"line\":1,\"col\":4,\"end_line\":1,\"end_col\":9"),
        "got: {stdout}"
    );
}

/// TICKET-079/TICKET-080 (d): `import X from M` gets the same near-miss `help` the qualified
/// `M.X` path already has, and its span covers the MEMBER name, not `import`.
#[test]
fn import_from_member_miss_suggests_and_spans_the_member() {
    let t = TmpDir::new();
    t.write(
        "pkg/mathx.chz",
        "fn double(x: int) -> int {\n    return x * 2\n}\n",
    );
    let entry = t.write(
        "e1.chz",
        "import doubel from pkg.mathx\nfn main(): print(1)\n",
    );

    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .args(["check", entry.to_str().unwrap(), "--errors=json"])
        .output()
        .expect("run chezzi check --errors=json");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stdout = stdout.trim();
    assert!(
        stdout.contains("\"col\":8,\"end_line\":1,\"end_col\":14"),
        "span must cover 'doubel' (col 8..14), got: {stdout}"
    );
    assert!(
        stdout.contains("\"help\":\"did you mean 'double'?\""),
        "got: {stdout}"
    );
}

/// Run `chezzi check <file> <extra..>` on `src` and return (stdout, stderr).
fn check_source(src: &str, extra: &[&str]) -> (String, String) {
    let t = TmpDir::new();
    let p = t.write("c.chz", src);
    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .arg("check")
        .arg(p.to_str().unwrap())
        .args(extra)
        .output()
        .expect("run chezzi check");
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn match_arm_variant_typo_reports_one_error() {
    let src = "enum E {\n    Alpha\n    Beta\n}\n\ne := E.Alpha\nmatch e {\n    E.Alpah: print(1)\n    E.Beta: print(2)\n}\n";
    let (stdout, stderr) = check_source(src, &["--errors=json"]);
    let n = stdout.matches("\"severity\":\"error\"").count();
    assert_eq!(
        n, 1,
        "a variant typo must report exactly one error, got {n}:\nstdout={stdout}\nstderr={stderr}"
    );
    assert!(
        stdout.contains("Alpah") && stdout.contains("Alpha"),
        "stdout={stdout}"
    );
}

#[test]
fn literal_end_col_spans_the_whole_literal() {
    let (stdout, stderr) = check_source("x: int = \"hello there\"\n", &["--errors=json"]);
    assert!(
        stdout.contains("\"end_col\":23"),
        "end_col must cover the 13-char literal (col 10..23), stdout={stdout} stderr={stderr}"
    );
}

#[test]
fn stray_indent_message_is_english() {
    let (stdout, stderr) = check_source("x := 1\n    y := 2\n", &[]);
    let all = format!("{stdout}{stderr}");
    assert!(
        !all.contains("unexpected an ") && !all.contains("unexpected a "),
        "message must not put an article after 'unexpected', got: {all}"
    );
}

/// Count `"severity":"error"` objects in `--errors=json` stdout.
fn error_count(stdout: &str) -> usize {
    stdout.matches("\"severity\":\"error\"").count()
}

#[test]
fn variant_typo_outside_a_match_reports_one_error() {
    let src = "enum E {\n    Alpha\n    Beta\n}\n\ne := E.Alpah\n";
    let (stdout, stderr) = check_source(src, &["--errors=json"]);
    assert_eq!(error_count(&stdout), 1, "stdout={stdout} stderr={stderr}");
    assert!(
        stdout.contains("enum 'E' has no variant 'Alpah'")
            && stdout.contains("\"help\":\"did you mean 'Alpha'?\""),
        "stdout={stdout}"
    );
}

#[test]
fn a_genuine_non_exhaustive_match_still_reports() {
    let src =
        "enum E {\n    Alpha\n    Beta\n}\n\ne := E.Alpha\nmatch e {\n    E.Beta: print(2)\n}\n";
    let (stdout, stderr) = check_source(src, &["--errors=json"]);
    assert_eq!(error_count(&stdout), 1, "stdout={stdout} stderr={stderr}");
    assert!(
        stdout.contains("non-exhaustive match on E: missing Alpha"),
        "stdout={stdout}"
    );
}

#[test]
fn a_nested_pattern_variant_typo_reports_one_error() {
    let src = "enum P {\n    Pair(int, int)\n}\n\nenum Q {\n    One(P)\n}\n\nq := Q.One(P.Pair(1,2))\nmatch q {\n    Q.One(P.Pari(a, b)): print(a)\n}\n";
    let (stdout, stderr) = check_source(src, &["--errors=json"]);
    assert_eq!(
        error_count(&stdout),
        1,
        "a nested variant typo must report exactly one error:\nstdout={stdout} stderr={stderr}"
    );
    assert!(
        stdout.contains("Pari") && stdout.contains("\"help\":\"did you mean 'Pair'?\""),
        "stdout={stdout}"
    );
}

/// A non-exhaustive match plus one error that is NOT in an arm pattern keeps both errors.
fn assert_non_exhaustive_plus(src: &str, other: &str) {
    let (stdout, stderr) = check_source(src, &["--errors=json"]);
    assert_eq!(
        error_count(&stdout),
        2,
        "expected the non-exhaustive error plus `{other}`:\nstdout={stdout} stderr={stderr}"
    );
    assert!(
        stdout.contains("non-exhaustive match on E: missing Alpha"),
        "stdout={stdout}"
    );
    assert!(stdout.contains(other), "stdout={stdout}");
}

#[test]
fn a_non_exhaustive_match_with_an_arm_body_error_still_reports() {
    assert_non_exhaustive_plus(
        "enum E {\n    Alpha\n    Beta\n}\n\ne := E.Alpha\nmatch e {\n    E.Beta: print(nope)\n}\n",
        "unknown name 'nope'",
    );
}

#[test]
fn a_non_exhaustive_match_with_a_bad_guard_still_reports() {
    assert_non_exhaustive_plus(
        "enum E {\n    Alpha\n    Beta\n}\n\ne := E.Alpha\nmatch e {\n    E.Alpha if 3: print(1)\n    E.Beta: print(2)\n}\n",
        "match guard must be bool, found int",
    );
}

#[test]
fn a_non_exhaustive_match_expression_with_an_arm_body_error_still_reports() {
    assert_non_exhaustive_plus(
        "enum E {\n    Alpha\n    Beta\n}\n\ne := E.Alpha\nv := match e {\n    E.Beta: nope\n}\nprint(v)\n",
        "unknown name 'nope'",
    );
}

#[test]
fn a_non_exhaustive_recover_tail_match_with_an_arm_body_error_still_reports() {
    assert_non_exhaustive_plus(
        "enum E {\n    Alpha\n    Beta\n}\n\nfn pick() -> E {\n    return E.Alpha\n}\n\nr := recover {\n    match pick() {\n        E.Beta: nope\n    }\n}\nprint(r)\n",
        "unknown name 'nope'",
    );
}

#[test]
fn float_literal_end_col_spans_the_whole_literal() {
    let (stdout, stderr) = check_source("x: str = 1.5\n", &["--errors=json"]);
    assert!(
        stdout.contains("\"col\":10,\"end_line\":1,\"end_col\":13"),
        "end_col must cover the 3-char literal `1.5` (col 10..13), stdout={stdout} stderr={stderr}"
    );
}

#[test]
fn a_non_hashable_set_annotation_reports_one_error() {
    let (stdout, stderr) = check_source("s: Set[(int,float)] = {(1,2.5)}\n", &["--errors=json"]);
    assert_eq!(
        error_count(&stdout),
        1,
        "the annotation and the literal are one fact:\nstdout={stdout} stderr={stderr}"
    );
    assert!(
        stdout.contains("Set element type must implement Hashable"),
        "stdout={stdout}"
    );
}

#[test]
fn a_non_hashable_map_annotation_reports_one_error() {
    let (stdout, stderr) = check_source(
        "m: Map[(int,float), int] = {(1,2.5): 3}\n",
        &["--errors=json"],
    );
    assert_eq!(
        error_count(&stdout),
        1,
        "the annotation and the literal are one fact:\nstdout={stdout} stderr={stderr}"
    );
    assert!(
        stdout.contains("Map key type must implement Hashable"),
        "stdout={stdout}"
    );
}

#[test]
fn a_hashable_annotation_still_reports_a_bad_element() {
    let (stdout, stderr) = check_source("s: Set[int] = {1.5}\n", &["--errors=json"]);
    assert_eq!(error_count(&stdout), 2, "stdout={stdout} stderr={stderr}");
    assert!(
        stdout.contains("set element type must implement Hashable")
            && stdout.contains("found float"),
        "stdout={stdout}"
    );
    assert!(
        stdout.contains("set element: expected int, found float"),
        "stdout={stdout}"
    );
}

/// The annotation's reported reason must not outlive its own statement: the second statement's
/// literal has the byte-identical reason and no annotation, so it is that line's only diagnostic.
#[test]
fn a_later_unannotated_literal_of_the_same_type_still_reports() {
    let (stdout, stderr) = check_source(
        "s: Set[(int,float)] = {(1,2.5)}\nt := {(3,4.5)}\n",
        &["--errors=json"],
    );
    assert_eq!(error_count(&stdout), 2, "stdout={stdout} stderr={stderr}");
    assert!(
        stdout.contains("\"message\":\"Set element type must implement Hashable")
            && stdout.contains("\"message\":\"set element type must implement Hashable"),
        "stdout={stdout}"
    );
    assert!(stdout.contains("\"line\":2,\"col\":7"), "stdout={stdout}");
}

/// `--errors=json` reads the one type renderer, so its message text prints the sugar.
#[test]
fn errors_json_prints_carrier_sugar() {
    let t = TmpDir::new();
    let main = t.write("main.chz", "x: int?? = true\n");
    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .args(["check", main.to_str().unwrap(), "--errors=json"])
        .output()
        .expect("run chezzi check --errors=json");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("variable of type int??"), "stdout={stdout}");
    assert!(!stdout.contains("Option["), "stdout={stdout}");
}

/// TICKET-228 (D6) — a near miss of `Option` names no type the language does not have, in the
/// machine channel too.
#[test]
fn near_miss_help_names_no_removed_spelling() {
    let t = TmpDir::new();
    let path = t.write("opt.chz", "x: option = 1\n");
    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .args(["check", path.to_str().unwrap(), "--errors=json"])
        .output()
        .expect("run chezzi check --errors=json");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("unknown type 'option'") && !stdout.contains("Option"),
        "got: {stdout}"
    );
}

/// No implicit wrap: a plain value at a carrier slot is an error whose JSON message carries the
/// `?x` fix-it, at the value's own span (the span a `?` goes in front of).
#[test]
fn plain_value_at_carrier_slot_carries_the_fix_it() {
    let t = TmpDir::new();
    let bad = t.write("bad.chz", "fn f() -> int? {\n    return 5\n}\nprint(f())\n");
    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .args(["check", "--errors=json", bad.to_str().unwrap()])
        .output()
        .expect("run chezzi check --errors=json");
    assert!(
        !out.status.success(),
        "a plain return at int? must exit non-zero"
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains(
            "\"line\":2,\"col\":12,\"end_line\":2,\"end_col\":13,\"severity\":\"error\",\
             \"message\":\"expected return type int?, found int — write ?x (a plain value is \
             never wrapped on its own)\"}"
        ),
        "got: {stdout}"
    );
}
