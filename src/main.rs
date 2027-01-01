//! Chezzi — a fast, statically-typed, Python-feel scripting language.
//!
//! Design spec: docs/reference/spec/
//!
//! Pipeline: source.chz → lexer → parser → desugar → checker → compiler → bytecode VM

// `src/main.rs` is a thin CLI shim over the `chezzi` **library** crate (`src/lib.rs`): the front-end
// modules live there as `pub mod`s and compile once, so this binary declares no modules of its own —
// it just imports the pieces the CLI body drives. (The grammar `conformance` suite and the VM's own
// golden tests — `src/vm/golden_tests.rs`, the single-engine replacement for the deleted
// serial-vs-M:N parity tests — now live + run once in the lib's test target, not in this bin.)
use chezzi::{
    checker, editor, lexer, macro_expand, manifest, native, packages, parser, resolver, run,
    test_runner, vm,
};

use std::process::ExitCode;

/// The command names `did_you_mean` suggests from and `USAGE`'s `COMMANDS:` block documents — kept
/// in step: a command added to one and not the other is either undocumented or unsuggestable.
const COMMAND_NAMES: [&str; 14] = [
    "init", "run", "test", "check", "build", "add", "fetch", "vendor", "tokens", "ast", "expand",
    "docs", "version", "help",
];

const USAGE: &str = "\
chezzi — the Chezzi language toolchain

USAGE:
    chezzi <command> [flags] <file.chz> [program args...]
    chezzi run [flags] [-- program args...]   # no file: runs the manifest [project] entrypoint

COMMANDS:
    init    [dir]    Scaffold a new Chezzi project (manifest + src; never overwrites)
    run     [file]   Type-check, then run on the bytecode VM (no file → manifest entrypoint)
    test    [path]   Run every test in *_test.chz files
    check   <file>   Type-check only; report errors
    build   [file]   Write the program and chezzi to one file that runs without both (Linux only; no
                     file → manifest entrypoint); flag: -o <name>
    add     <spec>   Add a dependency (`../dir`, `https://…`, `URL@v1.2.3`); flags: --as <name>
    fetch            Download dependencies and write chezzi.lock; flags: --locked, --force
    vendor           Copy dependencies into vendor/ for offline builds; flag: --locked
    tokens  <file>   Print the token stream
    ast     <file>   Print the parsed AST
    expand  <file>   Type-check nothing: run the macros and print each expansion, in source order
    docs    [topic]  Print docs: language topics, generated stdlib pages, or the full bundle
    version          Print the toolchain version (also chezzi --version / -V)
    help             Show this message

FLAGS:
    --errors=json    Emit type errors AND warnings as JSON (for `check` / `run`); on `run` the array
                     is stdout's FIRST line, followed by the program's own output
    --parallel       Accepted no-op alias (`run` only) — the engine is the default already
    --threads=N      Worker threads for the engine (0 = all cores; env: CHEZZI_THREADS)
    --max-heap=N     (`test`) Hard-abort any test whose live heap (all its tasks together) exceeds
                     N bytes — a runaway-alloc guard, bucketed OVER-MEMORY (0/omitted = off)
    --jobs=N         (`test`) Run up to N test files at the same time, each in a process of its own
                     (default: half of the cores, at most 16). The report is the same for every N.
    --timeout=N      (`test`) Hard-abort any test running longer than N ms — a wall-clock guard,
                     bucketed TIMED-OUT (0/omitted = off)

`chezzi test` SELECTION + OUTPUT (all opt-in). A failing test's captured stdout is shown under its
line and its stderr on fd 2:
    -k, --filter S   Run only tests whose name (`outer > inner` for a nested one) contains S; the
                     summary notes how many were filtered out. Zero matches = clear failure.
    --fail-fast      Stop at the first non-pass verdict (deterministic order: sorted files, then each
                     file's tests in declaration order).
    --show-output    Also show a PASSING test's captured output (a failing test's is always shown,
                     as in `cargo test`). Stdout is byte-exact, indented under the test's line; stderr
                     goes to fd 2, as one block per test.
    --errors=json    Emit ONLY a JSON document ({tests:[{name,file,line?,status,message?,tasks?,also?,duration_ms}],totals})
                     for CI/editors — suppresses the human PASS/FAIL lines (mirrors `check --errors=json`).
    -q, --quiet      Dots (`.`/`F`/`E`/`M`/`T`) per test + the summary only (no per-test lines).
    -v, --verbose    Per-test lines + per-test timing (`(Nms)`) + a total (`-q`/`-v` are exclusive).
    --color=MODE     auto (default; on iff stdout is a tty) | always | never — colors the verdict tag.

NOTE: flags must come BEFORE the file path. Anything after the file is passed
      to the program as an argument, so `chezzi run prog.chz --threads=4` hands
      `--threads=4` to the program instead of sizing the engine. Use `chezzi run --threads=4 prog.chz`.
      With NO file — a bare `chezzi run` on a manifest `entrypoint` — there is no file to put
      arguments after, so `--` is the terminator: `chezzi run -- hello` passes `hello` to the
      program. It works after a file path too (`chezzi run prog.chz -- hello`), and the `--` itself
      is consumed.
";

fn main() -> ExitCode {
    #[cfg(target_os = "linux")]
    if let Some(program) = chezzi::build::own_program() {
        return report_sched_stats(report_sched_seed(run_built_program(program)));
    }
    // `args_os`, not `args`: `std::env::args()` PANICS on a non-UTF-8 argument, so hostile bytes in
    // argv (or in the script path) aborted the CLI with rc=101 before the program ever started.
    // Decoding is LOSSY (invalid bytes → U+FFFD) — argv reaches Chezzi as `str`; documented in
    // Generated stdlib docs (`chezzi docs std.os`).
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let cmd = args.first().map(String::as_str).unwrap_or("help");
    if matches!(cmd, "run" | "test") {
        native::process::raise_open_files();
    }

    match cmd {
        "help" | "-h" | "--help" => {
            chezzi::out!("{USAGE}");
            ExitCode::SUCCESS
        }
        "version" | "-V" | "--version" => {
            chezzi::outln!("chezzi {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        "tokens" => cmd_tokens(args.get(1)),
        "ast" => cmd_ast(args.get(1)),
        "expand" => cmd_expand(args.get(1)),
        "check" => cmd_check(&args[1..]),
        "build" => cmd_build(&args[1..]),
        "add" => cmd_add(&args[1..]),
        "fetch" => cmd_fetch(&args[1..]),
        "vendor" => cmd_vendor(&args[1..]),
        "run" => report_sched_stats(report_sched_seed(cmd_run(&args[1..]))),
        "test" => report_sched_stats(report_sched_seed(cmd_test(&args[1..]))),
        "init" => cmd_init(&args[1..]),
        "docs" => cmd_docs(&args[1..]),
        other => {
            chezzi::errln!("chezzi: unknown command '{other}'");
            if let Some(help) =
                checker::suggest::did_you_mean(other, &COMMAND_NAMES.map(str::to_string))
            {
                chezzi::errln!("help: {help}");
            }
            chezzi::errln!();
            chezzi::out!("{USAGE}");
            ExitCode::FAILURE
        }
    }
}

/// `chezzi expand <file>` — resolve + expand the macros, print one line per expansion in source
/// order: `<line>:<col> @<macro> -> <expanded source>` (plan item 8). This is a debugging view of
/// the pre-desugar splice; it type-checks nothing after expanding (use `check` for that).
fn cmd_expand(path: Option<&String>) -> ExitCode {
    let Some(path) = path else {
        chezzi::errln!("chezzi expand: missing file argument\nusage: chezzi expand <file.chz>");
        return ExitCode::FAILURE;
    };
    let file = std::path::Path::new(path);
    let project_root = resolver::canonical_or_abs(&resolver::find_root(file));
    let package_set = match packages::load_project(&project_root) {
        Ok(set) => set,
        Err(msg) => {
            chezzi::errln!("chezzi: {msg}");
            return ExitCode::FAILURE;
        }
    };
    let result = chezzi::macro_expand::build_graph_report(
        file,
        None,
        Some(project_root),
        package_set,
        &mut |line| {
            chezzi::outln!("{line}");
        },
    );
    match result {
        Ok(_) => ExitCode::SUCCESS,
        Err(e) => {
            chezzi::errln!("{e}");
            ExitCode::FAILURE
        }
    }
}

/// `chezzi tokens <file>` — read a source file, run the lexer, print the token stream.
///
/// This is plumbing (provided). It calls into YOUR `lexer` module. Until you implement the
/// lexer's `todo!()`s, running this will panic at the `todo!` — that's expected.
fn cmd_tokens(path: Option<&String>) -> ExitCode {
    let Some(path) = path else {
        chezzi::errln!("chezzi tokens: missing file argument\nusage: chezzi tokens <file.chz>");
        return ExitCode::FAILURE;
    };

    let Some(source) = read_source(path) else {
        return ExitCode::FAILURE;
    };

    match lexer::tokenize(&source) {
        Ok(tokens) => {
            use std::io::Write;
            let stdout = std::io::stdout();
            let mut lock = stdout.lock();
            for tok in &tokens {
                if let Err(e) = writeln!(lock, "{:?}", tok.kind) {
                    chezzi::errln!("{}", stdout_write_error("tokens", &e));
                    return ExitCode::FAILURE;
                }
            }
            if let Err(e) = lock.flush() {
                chezzi::errln!("{}", stdout_write_error("tokens", &e));
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            chezzi::errln!("{e}");
            ExitCode::FAILURE
        }
    }
}

/// `chezzi ast <file>` — lex, parse, and print the AST: `{:#?}`, or one-line `{:?}` past
/// `ast::AST_DUMP_MAX_PRETTY_DEPTH` (W12-21). (M2)
fn cmd_ast(path: Option<&String>) -> ExitCode {
    let Some(path) = path else {
        chezzi::errln!("chezzi ast: missing file argument\nusage: chezzi ast <file.chz>");
        return ExitCode::FAILURE;
    };

    let Some(source) = read_source(path) else {
        return ExitCode::FAILURE;
    };

    // Lex + parse + the `{:#?}` Debug walk of the whole AST on the dedicated front-end stack: the
    // Debug walk recurses once per AST node, and a deep-but-valid buffer (left-leaning chains the
    // parser's recursive MAX_DEPTH guard never sees) can overflow a caller stack — see
    // `chezzi::on_frontend_stack`. `println!` runs INSIDE the closure so it keeps streaming through
    // stdout's `LineWriter` as the Debug walk produces it; building a `String` first and printing it
    // outside would materialise the whole render up front (`{:#?}` indentation is quadratic in depth)
    // before the first byte reaches stdout. Only the exit-code mapping stays on the main thread. A
    // broken-pipe panic from `println!` still unwinds through `on_frontend_stack`'s `resume_unwind`
    // onto this thread with the same exit code as before (101). The panic line now names
    // `<unnamed>` rather than `main`, since the write happens on the spawned thread and
    // `resume_unwind` does not re-run the panic hook — measured, and the only observable delta.
    let result: Result<(), String> = chezzi::on_frontend_stack(move || {
        use std::io::Write;
        let tokens = lexer::tokenize(&source).map_err(|e| e.to_string())?;
        let module = parser::parse(tokens).map_err(|e| e.to_string())?;
        let stdout = std::io::stdout();
        let mut lock = stdout.lock();
        chezzi::ast::write_dump(&mut lock, &module).map_err(|e| stdout_write_error("ast", &e))?;
        lock.flush().map_err(|e| stdout_write_error("ast", &e))?;
        Ok(())
    });

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            chezzi::errln!("{e}");
            ExitCode::FAILURE
        }
    }
}

/// `chezzi check <file> [--errors=json]` — lex, parse, and type-check, reporting all errors. (M4)
fn cmd_check(args: &[String]) -> ExitCode {
    let Some((path, json)) = parse_file_and_flags("check", args) else {
        return ExitCode::FAILURE;
    };
    let Some(source) = read_source(&path) else {
        return ExitCode::FAILURE;
    };
    // A zero-byte entry is an ERROR, not an empty program — see `## Decisions` in TICKET-001: this is
    // a deliberate divergence from CPython, confined to this CLI layer (never `resolver`/`vm`).
    if source.is_empty() {
        chezzi::errln!("chezzi check: '{path}' is empty - there is no program to check");
        return ExitCode::FAILURE;
    }

    // `chezzi check` is file-only (no bare/manifest mode), so the root is the nearest marker walking
    // up from the file — pass `None`. The entry FUNCTION is derived from the project manifest when
    // this file IS the declared entry module (`manifest::entry_fn_for`), so a static check of an
    // entry module a project cannot start reports it.
    let entry_path = std::path::Path::new(&path);
    let (outcome, warns, files, _graph) =
        type_check(&path, None, EntryGate::FromManifest, Some(source.clone()));
    // `check`'s stdout IS the diagnostic document, so in machine mode the warnings ride the single
    // array the arms below print; in plain text they precede the verdict on stderr. Exactly one of
    // the two — the `!json` guard is what keeps a warning from being printed on both streams.
    if !json {
        report_check_warnings(&warns, &files, Some((entry_path, &source)));
    }
    match outcome {
        CheckOutcome::Ok => {
            // Warnings are not errors: the verdict and the exit code are unchanged. In JSON mode
            // they ARE the array (`[]` when there are none), so a machine consumer sees them.
            if json {
                chezzi::outln!("{}", diags_json(&warns, &files));
            } else {
                chezzi::outln!("ok: no type errors");
            }
            ExitCode::SUCCESS
        }
        CheckOutcome::Errors(errs) => {
            report_check_errors(&errs, &warns, &files, json, Some((entry_path, &source)));
            ExitCode::FAILURE
        }
        CheckOutcome::Fatal {
            text,
            message,
            span,
        } => {
            report_fatal(
                &text,
                &message,
                span,
                &files,
                json,
                Some((entry_path, &source)),
            );
            ExitCode::FAILURE
        }
    }
}

/// `chezzi run [file] [--errors=json] [--parallel] [--threads=N]` — type-check first, then execute on
/// the bytecode VM. With NO file argument, the project's manifest entrypoint is run: the project root
/// is found by walking up from the cwd for `chezzi.toml`, and its `[project] entrypoint` (a dotted
/// module path, e.g. `"src.main"`) is resolved root-relatively and run. The VM runs the real
/// OS-thread (M:N) engine — the sole engine. `--parallel` is kept as an accepted no-op alias.
/// `--threads=N` (or the `CHEZZI_THREADS` env var) sizes the engine's worker pool — `0` (or omitted)
/// = all cores; the flag wins over the env var.
fn cmd_run(args: &[String]) -> ExitCode {
    let mut path = None;
    let mut json = false;
    // `--threads=N` worker count for the engine. `0` = all cores. `None` = unset (fall through to
    // `CHEZZI_THREADS`, then auto). The flag wins over env.
    let mut threads_flag: Option<usize> = None;
    // Positional args after the script path are the program's own args (std.os.args).
    // GOTCHA: this means flags MUST precede the file — `chezzi run prog.chz --threads=4`
    // treats `--threads=4` as a program arg (path is already set), not an engine size.
    // Correct form: `chezzi run --threads=4 prog.chz`.
    let mut prog_args: Vec<String> = Vec::new();
    // Once a bare `--` terminator is seen, every remaining arg is forwarded to the program
    // unchanged (even one shaped like a flag), and the `--` itself is consumed, not forwarded.
    // This applies whether or not a file path has already been set, so it covers manifest-mode
    // `chezzi run -- --dir logs` (no path ever set) as well as `chezzi run file.chz -- --dir logs`.
    // Only a `--` in TERMINATOR position (no program arg yet) is consumed: a `--` after a program arg
    // is the program's own and is forwarded, as Go/Python/`cargo run` do (`f.chz a -- b` → `a -- b`).
    let mut forwarding = false;
    for arg in args {
        if forwarding {
            prog_args.push(arg.clone());
            continue;
        }
        match arg.as_str() {
            "--" if prog_args.is_empty() => forwarding = true,
            _ if path.is_some() => prog_args.push(arg.clone()),
            "--errors=json" => json = true,
            "--parallel" => {} // accepted no-op alias — the engine is the default already
            s if s.starts_with("--threads=") => {
                let v = &s["--threads=".len()..];
                match v.parse::<usize>() {
                    Ok(n) => threads_flag = Some(n),
                    Err(_) => {
                        chezzi::errln!(
                            "chezzi run: --threads expects a non-negative integer (0 = all cores), got '{v}'"
                        );
                        return ExitCode::FAILURE;
                    }
                }
            }
            other if other.starts_with("--") => {
                chezzi::errln!("chezzi run: unknown flag '{other}'");
                return ExitCode::FAILURE;
            }
            other => path = Some(other.to_string()),
        }
    }
    // No file argument → run the project manifest's entrypoint. Find the project root by walking up
    // from the cwd for `chezzi.toml`, parse it, and resolve `[project] entrypoint` (a dotted module
    // path) root-relatively. This keeps imports root-relative (build_graph walks up to the same
    // marker), so a bare `chezzi run` from anywhere in the project runs the configured entry.
    // An explicit `chezzi run <file>` is script-mode (run the file's top-level, no entry fn). The
    // bare `chezzi run` resolves the manifest entrypoint, which MAY name a function to call
    // (`module:function`) — `entry_fn` is `Some` only in that case.
    // `root_override` enforces the "one root per run" invariant. Bare `chezzi run` (no file) pins the
    // module-graph root to the manifest that declared the entrypoint (found by walking up from the
    // cwd) — computed ONCE here and reused for BOTH the pre-run type check AND the VM run, so every
    // `import` resolves against the SAME root that located the entry file (never a nested chezzi.toml
    // the entry sits under). An explicit `chezzi run <file>` keeps `None` → the graph builders derive
    // the root by walking up from the file (nearest marker, the conventional file-run behavior).
    let (path, entry_fn, root_override): (String, Option<String>, Option<std::path::PathBuf>) =
        match path {
            Some(p) => (p, None, None),
            None => match resolve_entrypoint("run") {
                Ok((p, f, root)) => (p, f, Some(root)),
                Err(msg) => {
                    chezzi::errln!("{msg}");
                    return ExitCode::FAILURE;
                }
            },
        };

    // Resolve the engine's worker count. An explicit `--threads` wins; otherwise `CHEZZI_THREADS`
    // applies. `0`/unset both mean auto (all cores).
    if let Some(n) = threads_flag {
        vm::set_worker_count(n);
    } else {
        apply_env_worker_count(Some("run"));
    }
    apply_env_sched_seed(Some("run"));

    let checked = checked_program(
        "run",
        &path,
        entry_fn.as_deref(),
        root_override.as_deref(),
        json,
    );
    let Some((graph, tables, _)) = checked else {
        return ExitCode::FAILURE;
    };
    run_program(
        graph,
        Some(tables),
        prog_args,
        entry_fn.as_deref(),
        "chezzi run",
    )
}

/// The checked program at `path`, the tables of its check and its source, for `chezzi run` and `chezzi build` (`cmd`). `None` when it
/// has an error, which is printed.
fn checked_program(
    cmd: &str,
    path: &str,
    entry_fn: Option<&str>,
    root: Option<&std::path::Path>,
    json: bool,
) -> Option<(resolver::ModuleGraph, checker::CompileTables, String)> {
    let source = read_source(path)?;
    // A zero-byte entry is an ERROR, not an empty program — see `## Decisions` in TICKET-001: this is
    // a deliberate divergence from CPython, confined to this CLI layer (never `resolver`/`vm`).
    if source.is_empty() {
        chezzi::errln!("chezzi {cmd}: '{path}' is empty - there is no program to run");
        return None;
    }

    // Pre-run type check: type errors block execution (no partial output). Pins the SAME root the VM
    // will run (below), so the checker and the VM never disagree on which same-named module to load.
    // Bare `chezzi run` gates on the entrypoint it resolved; an explicit `chezzi run <file>` is
    // SCRIPT mode — it runs the top level and invokes nothing, so the gate is not its business even
    // when the file happens to be the manifest's entry module (`chezzi check` still reports it).
    let gate = match entry_fn {
        Some(f) => EntryGate::Named(f),
        None => EntryGate::Script,
    };
    let entry_path = std::path::Path::new(path);
    let (outcome, warns, files, graph) = type_check(path, root, gate, Some(source.clone()));
    // In JSON mode `run`'s warnings ride the one stdout array, the same shape `check --errors=json`
    // uses, since stdout's first line is always the document a consumer reads. In plain text they
    // stay on stderr, printed here unguarded, ahead of the program's own output. A `Fatal` below is
    // raised before the checker runs, so `warns` is always empty in that arm.
    if !json {
        report_check_warnings(&warns, &files, Some((entry_path, &source)));
    }
    match outcome {
        CheckOutcome::Ok => {
            if json {
                chezzi::outln!("{}", diags_json(&warns, &files));
            }
            // `type_check` returns the graph exactly when the outcome is `Ok`.
            let (graph, tables) = graph.expect("a checked run carries its graph");
            Some((graph, tables, source))
        }
        CheckOutcome::Errors(errs) => {
            report_check_errors(&errs, &warns, &files, json, Some((entry_path, &source)));
            None
        }
        CheckOutcome::Fatal {
            text,
            message,
            span,
        } => {
            report_fatal(
                &text,
                &message,
                span,
                &files,
                json,
                Some((entry_path, &source)),
            );
            None
        }
    }
}

/// Run the checked `graph` with the arguments `prog_args`. `tables` are those of its check, `None` when another
/// process checked it (`chezzi build`). `name` starts the message of a failed write.
fn run_program(
    graph: resolver::ModuleGraph,
    tables: Option<checker::CompileTables>,
    prog_args: Vec<String>,
    entry_fn: Option<&str>,
    name: &str,
) -> ExitCode {
    // The CLI STREAMS: the VM writes each `print` straight to the real stdout as it happens (see
    // `HostConfig::stream`), so a prompt appears before its `read_line`, a long-running program is
    // not silent, and a spawned task's log is visible before its nursery joins. The lib helpers keep
    // the buffered sink instead, so `out`/`err` come back empty here. The native std modules read
    // args/env/stdin from a process-backed config.
    let mut cfg = native::HostConfig::from_process(prog_args);
    cfg.stream = true;
    let (errored, exit_code) = {
        let (_out, _err, result, code) = run::run_graph_with_entry(graph, tables, cfg, entry_fn);
        (result.err().map(|e| vm::format_trace(&e)), code)
    };
    // Drain + flush the stream writers before ANY exit path, so a trailing `print(…, end="")`, an
    // `os.exit` mid-line or a fatal trace does not lose its bytes.
    vm::flush_stream();
    // The exit status is decided HERE — the writer threads only record (`vm::stream`).
    if let Some(msg) = &errored {
        chezzi::errln!("{msg}");
    }
    // A stdout write that failed for anything but a closed reader (`> /dev/full`, a closed fd): the
    // output is truncated, so the run must not report success. A closed READER (`| head -1`) is a
    // clean end — the VM halted itself at its next `print` and its own status stands.
    if let Some(e) = vm::stream_error() {
        chezzi::errln!("{name}: cannot write stdout: {e}");
        return ExitCode::FAILURE;
    }
    // A last `print` into a just-closed pipe drops bytes but has NO next print site to fault at, so
    // the in-VM `stream_halt` never fired and `errored` is None (gap N1). `flush_stream()` above
    // blocked on the writer ack, so OUT_DEAD is now FINAL: fail deterministically instead of the old
    // race (exit 0 if the VM outran the writer's EPIPE, 1 if it lost) — matching Python's
    // `BrokenPipeError`. Outranked by a non-broken-pipe `stream_error` (handled just above) and by
    // `os.exit` (the `exit_code.is_none()` guard + the block below); skipped when the VM already
    // faulted (`errored.is_none()`), so no double-report. Same phrase as the mid-program fault.
    if errored.is_none()
        && exit_code.is_none()
        && let Some(why) = vm::out_dead_reason()
    {
        chezzi::errln!("{name}: {why}");
        return ExitCode::FAILURE;
    }
    // `std.os.exit(code)` takes precedence: a clean halt with the requested status.
    if let Some(code) = exit_code {
        return ExitCode::from(code as u8);
    }
    match errored {
        None => ExitCode::SUCCESS,
        Some(_) => ExitCode::FAILURE,
    }
}

/// Run the program that this binary holds: every argument is the program's.
#[cfg(target_os = "linux")]
fn run_built_program(program: Result<resolver::Bundle, String>) -> ExitCode {
    let mut args = std::env::args_os().map(|a| a.to_string_lossy().into_owned());
    let name = args.next().unwrap_or_default();
    let name = name.rsplit('/').next().unwrap_or_default();
    let program = match program {
        Ok(program) => program,
        Err(why) => {
            chezzi::errln!("{name}: {why}");
            return ExitCode::FAILURE;
        }
    };
    native::process::raise_open_files();
    apply_env_worker_count(None);
    apply_env_sched_seed(None);
    let program = program.install();
    match chezzi::build::graph_of(program) {
        Ok(graph) => run_program(
            graph,
            None,
            args.collect(),
            program.entry_fn.as_deref(),
            name,
        ),
        Err(e) => {
            chezzi::errln!("{name}: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `chezzi build [file] [-o name]`: type-check, then write the program to one file (`chezzi::build`). The
/// program is the one that `chezzi run [file]` runs.
#[cfg(target_os = "linux")]
fn cmd_build(args: &[String]) -> ExitCode {
    match build_program(args) {
        Ok(Some(said)) => {
            chezzi::outln!("{said}");
            ExitCode::SUCCESS
        }
        Ok(None) => ExitCode::FAILURE,
        Err(msg) => {
            chezzi::errln!("chezzi build: {msg}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn cmd_build(_args: &[String]) -> ExitCode {
    chezzi::errln!("chezzi build: only Linux is supported");
    ExitCode::FAILURE
}

/// What to print after a build. `Ok(None)` when the program has an error, which is printed already.
#[cfg(target_os = "linux")]
fn build_program(args: &[String]) -> Result<Option<String>, String> {
    let (mut file, mut out) = (None, None);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-o" => out = Some(args.next().ok_or("-o expects a file name")?.clone()),
            flag if flag.starts_with('-') => return Err(format!("unknown flag '{flag}'")),
            path if file.is_none() => file = Some(path.to_string()),
            extra => return Err(format!("unexpected extra argument '{extra}'")),
        }
    }
    if resolver::std_override_root().is_some() {
        return Err("CHEZZI_STD is set, and a built program has the std of its chezzi".to_string());
    }
    let (path, entry_fn, root) = match file {
        Some(path) => (path, None, None),
        None => match resolve_entrypoint("build") {
            Ok((path, entry_fn, root)) => (path, entry_fn, Some(root)),
            Err(msg) => {
                chezzi::errln!("{msg}");
                return Ok(None);
            }
        },
    };
    let out = match (out, &root) {
        (Some(out), _) => out,
        (None, Some(root)) => project_name(root)?,
        (None, None) => stem_of(std::path::Path::new(&path)),
    };
    let out = std::path::Path::new(&out);
    chezzi::build::check_target(out)?;
    let checked = checked_program("build", &path, entry_fn.as_deref(), root.as_deref(), false);
    let Some((graph, ..)) = checked else {
        return Ok(None);
    };
    let bundle = resolver::Bundle::of(&graph, entry_fn.as_deref())?;
    let size = chezzi::build::write(bundle, out)?;
    let mb = size as f64 / 1e6;
    Ok(Some(format!("built {} ({mb:.1} MB)", out.display())))
}

/// The name of the program of the project at `root`: `[project] name`, or the name of the directory.
#[cfg(target_os = "linux")]
fn project_name(root: &std::path::Path) -> Result<String, String> {
    let name = packages::read_manifest(&root.join("chezzi.toml"))?.name;
    let name = name.unwrap_or_else(|| stem_of(root));
    if name.is_empty() || name.contains('/') {
        return Err(format!(
            "the project name {name:?} is no file name; name the program with -o"
        ));
    }
    Ok(name)
}

#[cfg(target_os = "linux")]
fn stem_of(path: &std::path::Path) -> String {
    let stem = path.file_stem().unwrap_or_default();
    stem.to_string_lossy().into_owned()
}

/// Parse a raw `CHEZZI_THREADS` value (as read from the env, or `None` if unset) into a worker
/// count. `None`/empty/whitespace-only means "not set" (`Ok(None)`, caller leaves the engine at its
/// existing default). A pure function — no I/O — so parsing is unit-tested directly instead of via
/// env-var mutation, which would race other tests in this binary.
fn resolve_threads_env(raw: Option<&str>) -> Result<Option<usize>, String> {
    match raw.map(str::trim) {
        None | Some("") => Ok(None),
        Some(s) => s.parse::<usize>().map(Some).map_err(|_| s.to_string()),
    }
}

/// Apply `CHEZZI_THREADS`, if set, to the engine's worker count. Shared by `cmd_run` (which layers an
/// explicit `--threads=N` flag on top — the flag wins, this is only the env fallback) and `cmd_test`
/// (env-only; `test` takes no `--threads` flag). `cmd` names the caller in the warning so an invalid
/// value is traceable to which subcommand read it; `None`: no warning.
///
/// Before this, `chezzi test` silently ignored `CHEZZI_THREADS` — only `cmd_run` read it
/// (`test_runner.rs`'s pre-M3.4 `over_memory_trips_on_an_all_native_task_body` test documented this
/// gap: "`CHEZZI_THREADS=1` does NOT reproduce that — the env var is read by `main::cmd_run`, not by
/// `run_tests_capped`"). That made a `CHEZZI_THREADS=2 chezzi test tests/chz` differential a no-op:
/// both runs used the same (auto) worker count. This closes it for `test` too.
fn apply_env_worker_count(cmd: Option<&str>) {
    match resolve_threads_env(std::env::var("CHEZZI_THREADS").ok().as_deref()) {
        Ok(Some(n)) => vm::set_worker_count(n),
        Ok(None) => {}
        Err(bad) => {
            if let Some(cmd) = cmd {
                chezzi::errln!(
                    "chezzi {cmd}: ignoring invalid CHEZZI_THREADS='{bad}' (expected a non-negative integer; 0 = all cores)"
                );
            }
        }
    }
}

/// TICKET-167 — `CHEZZI_SCHED_SEED=<u64>` switches the M:N scheduler's free choices to a seeded PRNG
/// (see `src/vm/sched_seed.rs`). Unset or blank leaves the engine unseeded.
fn apply_env_sched_seed(cmd: Option<&str>) {
    match vm::sched_seed::parse(std::env::var("CHEZZI_SCHED_SEED").ok().as_deref()) {
        Ok(Some(s)) => vm::sched_seed::init(s),
        Ok(None) => {}
        Err(bad) => {
            if let Some(cmd) = cmd {
                chezzi::errln!(
                    "chezzi {cmd}: ignoring invalid CHEZZI_SCHED_SEED='{bad}' (expected an unsigned 64-bit integer)"
                );
            }
        }
    }
}

/// Under `CHEZZI_SCHED_STATS=1`, print the run's worker count, demote count, deadlock count, wake
/// count and tick count to stderr:
/// `[sched-stats] workers=<n> demotes=<m> deadlocks=<k> wakes=<w> ticks=<t>`.
/// `workers` is [`vm::worker_count`], the one count the pool, every scheduler and the eager gate
/// are sized by; `demotes` is [`vm::demote_count`], how many workers handed their slot to a
/// replacement thread because a wait could not park; `deadlocks` is [`vm::deadlock_count`], how
/// many times every task of a run was asleep; `wakes` is [`vm::wake_count`], how many times an
/// idle or spinning worker was woken; `ticks` is [`vm::tick_count`], every 5 ms re-arm or poll
/// wakeup a wait took to notice a halt. `ticks` stays last.
fn report_sched_stats(code: ExitCode) -> ExitCode {
    if std::env::var_os("CHEZZI_SCHED_STATS").is_some() {
        chezzi::errln!(
            "[sched-stats] workers={} demotes={} deadlocks={} wakes={} ticks={}",
            vm::worker_count(),
            vm::demote_count(),
            vm::deadlock_count(),
            vm::wake_count(),
            vm::tick_count()
        );
    }
    code
}

/// TICKET-167 — on a nonzero exit under a seeded run, print the seed and worker count so the failure
/// replays (`## Decisions`: "The seed line prints only on a nonzero exit, and only to stderr").
fn report_sched_seed(code: ExitCode) -> ExitCode {
    if code != ExitCode::SUCCESS
        && let Some(s) = vm::sched_seed::seed()
    {
        let n = vm::worker_count();
        chezzi::errln!(
            "chezzi: scheduler seed {s} at {n} worker(s); replay with CHEZZI_SCHED_SEED={s} CHEZZI_THREADS={n}"
        );
    }
    code
}

/// Resolve what to run for a bare `chezzi run` or `chezzi build` (`cmd`, no file argument): find the project root by walking
/// up from the cwd for `chezzi.toml`, parse the manifest, require a `[project] entrypoint`, and map
/// it to a file root-relatively. The entrypoint is a dotted module path optionally suffixed with
/// `:function` (e.g. `"src.main:main"`) — when a function is named, the VM calls it after the
/// module's top-level runs. Returns `(resolved .chz path, Some(function), project_root)`, or a
/// ready-to-print error message. A bare `"src.main"` (no `:function`) yields `None` → run the module
/// top-level only. The `project_root` (the dir holding the manifest, found by walking up from the
/// cwd) is returned so the caller can pin it as the ONE module-graph root for the whole run — the
/// entry file was located relative to it, so every `import` must resolve relative to it too.
fn resolve_entrypoint(cmd: &str) -> Result<(String, Option<String>, std::path::PathBuf), String> {
    let cwd = std::env::current_dir()
        .map_err(|e| format!("chezzi {cmd}: cannot read current directory: {e}"))?;
    let root = resolver::find_root_from_dir(&cwd).ok_or_else(|| {
        format!("chezzi {cmd}: no file given and no chezzi.toml found (run from inside a project, or pass a file: chezzi {cmd} <file.chz>)")
    })?;
    let manifest_path = root.join("chezzi.toml");
    let src = std::fs::read_to_string(&manifest_path)
        .map_err(|e| format!("chezzi {cmd}: cannot read {}: {e}", manifest_path.display()))?;
    let manifest = manifest::parse(&src)
        .map_err(|e| format!("chezzi {cmd}: invalid {}: {e}", manifest_path.display()))?;
    let entrypoint = manifest.entrypoint.ok_or_else(|| {
        format!(
            "chezzi {cmd}: {} has no [project] entrypoint; add entrypoint = \"src.main:main\" or pass a file",
            manifest_path.display()
        )
    })?;
    let (module_path, entry_fn) = manifest::split_entrypoint(&entrypoint)
        .map_err(|e| format!("chezzi {cmd}: {} {e}", manifest_path.display()))?;
    let file = manifest::entrypoint_file(module_path, &root)
        .map_err(|e| format!("chezzi {cmd}: {} {e}", manifest_path.display()))?;
    Ok((
        file.to_string_lossy().into_owned(),
        entry_fn.map(str::to_string),
        root,
    ))
}

/// `chezzi test [path]` — discover + run every test in `*_test.chz` files under `path` (default
/// cwd; a single `*_test.chz` file runs that file; a directory is walked recursively). Reports
/// `PASS/FAIL name (file:line) msg` per test, a summary, and a non-zero exit if anything failed.
/// Runs on the M:N engine, sized by `CHEZZI_THREADS` like `chezzi run` (no `--threads` flag here).
///
/// Files run up to `--jobs` at a time ([`jobs`](chezzi::test_runner::jobs)); with the hidden
/// `--report-fd` this is the process of one of them.
fn cmd_test(args: &[String]) -> ExitCode {
    use chezzi::test_runner::{RunOpts, Verbosity, jobs};
    let mut path: Option<String> = None;
    let mut opts = RunOpts {
        jobs: jobs::default_jobs(),
        ..Default::default()
    };
    let mut report_fd = None;
    let mut saw_quiet = false;
    let mut saw_verbose = false;
    // `auto` (default) resolves to isatty; `always`/`never` force it. Kept as an enum'd string so the
    // resolution happens once, after the loop, against the real stdout.
    let mut color_mode = "auto";
    // Index-based so `-k`/`--filter` can consume the following argument (two-token form).
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "--fail-fast" => opts.fail_fast = true,
            "--show-output" => opts.show_output = true,
            "--errors=json" => opts.json = true,
            "-q" | "--quiet" => saw_quiet = true,
            "-v" | "--verbose" => saw_verbose = true,
            "-k" | "--filter" => {
                let Some(pat) = args.get(i + 1) else {
                    chezzi::errln!("chezzi test: {arg} expects a substring argument");
                    return ExitCode::FAILURE;
                };
                opts.filter = Some(pat.clone());
                i += 1; // consume the pattern
            }
            other if other.starts_with("--color=") => match &other["--color=".len()..] {
                m @ ("auto" | "always" | "never") => color_mode = m,
                bad => {
                    chezzi::errln!("chezzi test: --color expects auto|always|never, got '{bad}'");
                    return ExitCode::FAILURE;
                }
            },
            other if other.starts_with("--max-heap=") => {
                let raw = &other["--max-heap=".len()..];
                match raw.parse::<usize>() {
                    Ok(n) => opts.max_heap = n,
                    Err(_) => {
                        chezzi::errln!(
                            "chezzi test: --max-heap expects a byte count (a non-negative integer), got '{raw}'"
                        );
                        return ExitCode::FAILURE;
                    }
                }
            }
            other if other.starts_with("--timeout=") => {
                let raw = &other["--timeout=".len()..];
                match raw.parse::<u64>() {
                    Ok(n) => opts.timeout_ms = n,
                    Err(_) => {
                        chezzi::errln!(
                            "chezzi test: --timeout expects a millisecond count (a non-negative integer), got '{raw}'"
                        );
                        return ExitCode::FAILURE;
                    }
                }
            }
            other if other.starts_with("--jobs=") => {
                let raw = &other["--jobs=".len()..];
                match raw.parse::<usize>() {
                    Ok(n) if n > 0 => opts.jobs = n,
                    Ok(_) | Err(_) => {
                        chezzi::errln!(
                            "chezzi test: --jobs expects a number of files (an integer of at least 1), got '{raw}'"
                        );
                        return ExitCode::FAILURE;
                    }
                }
            }
            other
                if let Some(fd) = other
                    .strip_prefix(jobs::REPORT_FD)
                    .and_then(|raw| raw.parse().ok()) =>
            {
                report_fd = Some(fd);
            }
            other if other.starts_with("--") => {
                chezzi::errln!("chezzi test: unknown flag '{other}'");
                return ExitCode::FAILURE;
            }
            other if path.is_none() => {
                // The parent hands over a path that it found, whatever its bytes.
                if report_fd.is_none() && reject_lossy_path(other) {
                    return ExitCode::FAILURE;
                }
                path = Some(other.to_string())
            }
            _ => {
                chezzi::errln!("chezzi test: unexpected extra argument");
                return ExitCode::FAILURE;
            }
        }
        i += 1;
    }
    if saw_quiet && saw_verbose {
        chezzi::errln!("chezzi test: -q and -v are mutually exclusive");
        return ExitCode::FAILURE;
    }
    opts.verbosity = if saw_quiet {
        Verbosity::Quiet
    } else if saw_verbose {
        Verbosity::Verbose
    } else {
        Verbosity::Normal
    };
    // Resolve color: `always` forces on, `never` off, `auto` = stdout is a tty. The runner itself never
    // probes the tty (its `report.text` is a pure String the harness string-matches; `report.bytes` is
    // the byte-exact twin actually written below), so this is the ONE seam.
    opts.color = match color_mode {
        "always" => true,
        "never" => false,
        _ => std::io::IsTerminal::is_terminal(&std::io::stdout()),
    };
    // JSON is machine output: never colorize it.
    if opts.json {
        opts.color = false;
    }
    let root = path.unwrap_or_else(|| ".".to_string());
    // The engine is the M:N OS-thread VM, matching `chezzi run` — the sole engine. Same worker-count
    // knob as `run`, minus the `--threads` flag (env only; see `apply_env_worker_count`'s doc for
    // why this wasn't wired before).
    if let (Some(fd), Some(file)) = (report_fd, std::env::args_os().next_back()) {
        // The parent has said what is wrong with a variable.
        apply_env_worker_count(None);
        apply_env_sched_seed(None);
        jobs::run_child(fd, std::path::Path::new(&file), &opts);
    }
    apply_env_worker_count(Some("test"));
    apply_env_sched_seed(Some("test"));
    let report = test_runner::run_tests_opts(std::path::Path::new(&root), opts);
    // Byte-exact (W6-9r item 4): `report.bytes`, not `report.text`, so a test's `--show-output`
    // capture reaches fd 1 unchanged — matching `chezzi run` (W6-9) and `go test`. No explicit flush:
    // the report always ends in `\n`, so the `LineWriter` flushes, same as `print!` did.
    // ANY write failure — including a closed reader (`| head -1`) — truncates the report, so the run
    // must not report success. Measured against the reference runners with a PASSING run piped into
    // `head -1`: `go test -v` exits 141 (SIGPIPE), `pytest -s` exits 1 — neither treats a closed
    // reader as a clean pass. Matches `chezzi run`'s own broken-pipe handling (see `out_dead_reason`
    // above): a truncated report is a failure, full stop.
    if let Err(e) = std::io::Write::write_all(&mut std::io::stdout(), &report.bytes) {
        chezzi::errln!("{}", stdout_write_error("test", &e));
        return ExitCode::FAILURE;
    }
    // fd 2 is diagnostic-only: a failed write here does not change the verdict, unlike the fd 1
    // report write above.
    if !report.stderr_bytes.is_empty() {
        let _ = std::io::Write::write_all(&mut std::io::stderr(), &report.stderr_bytes);
    }
    if report.passed {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// The nearest project root walking up from the cwd, or the command's named error.
fn project_root_for(cmd: &str) -> Result<std::path::PathBuf, ExitCode> {
    let cwd = match std::env::current_dir() {
        Ok(d) => d,
        Err(e) => {
            chezzi::errln!("chezzi {cmd}: cannot read the current directory: {e}");
            return Err(ExitCode::FAILURE);
        }
    };
    resolver::find_root_from_dir(&cwd).ok_or_else(|| {
        chezzi::errln!("chezzi {cmd}: no chezzi.toml found (run from inside a project)");
        ExitCode::FAILURE
    })
}

/// `chezzi add <spec> [--as name]` — the one manifest edit, followed by a fetch.
fn cmd_add(args: &[String]) -> ExitCode {
    let mut spec: Option<String> = None;
    let mut as_name: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--as" => {
                i += 1;
                match args.get(i) {
                    Some(n) => as_name = Some(n.clone()),
                    None => {
                        chezzi::errln!("chezzi add: --as needs a name");
                        return ExitCode::FAILURE;
                    }
                }
            }
            s if s.starts_with("--as=") => as_name = Some(s["--as=".len()..].to_string()),
            s if s.starts_with("--") => {
                chezzi::errln!("chezzi add: unknown flag '{s}'");
                return ExitCode::FAILURE;
            }
            s if spec.is_none() => spec = Some(s.to_string()),
            _ => {
                chezzi::errln!("chezzi add: expected one spec, got an extra argument");
                return ExitCode::FAILURE;
            }
        }
        i += 1;
    }
    let Some(spec) = spec else {
        chezzi::errln!(
            "chezzi add: missing spec\nusage: chezzi add <../dir | https://… | URL@v1.2.3> [--as name]"
        );
        return ExitCode::FAILURE;
    };
    let root = match project_root_for("add") {
        Ok(r) => r,
        Err(c) => return c,
    };
    match packages::cli::add(&root, &spec, as_name.as_deref()) {
        Ok(msg) => {
            chezzi::outln!("{msg}");
            ExitCode::SUCCESS
        }
        Err(msg) => {
            chezzi::errln!("chezzi add: {msg}");
            ExitCode::FAILURE
        }
    }
}

/// `chezzi fetch [--locked] [--force]` — the only network command besides `add`.
fn cmd_fetch(args: &[String]) -> ExitCode {
    let mut locked = false;
    let mut force = false;
    for arg in args {
        match arg.as_str() {
            "--locked" => locked = true,
            "--force" => force = true,
            other => {
                chezzi::errln!("chezzi fetch: unknown argument '{other}'");
                return ExitCode::FAILURE;
            }
        }
    }
    let root = match project_root_for("fetch") {
        Ok(r) => r,
        Err(c) => return c,
    };
    match packages::fetch(&root, locked, force) {
        Ok(lock) if lock.is_empty() => {
            chezzi::outln!("no git dependencies");
            ExitCode::SUCCESS
        }
        Ok(lock) => {
            chezzi::outln!("fetched {} git package(s)", lock.packages.len());
            ExitCode::SUCCESS
        }
        Err(msg) => {
            chezzi::errln!("chezzi fetch: {msg}");
            ExitCode::FAILURE
        }
    }
}

/// `chezzi vendor [--locked]` — copy fetched packages into the project for offline builds.
fn cmd_vendor(args: &[String]) -> ExitCode {
    let mut locked = false;
    for arg in args {
        match arg.as_str() {
            "--locked" => locked = true,
            other => {
                chezzi::errln!("chezzi vendor: unknown argument '{other}'");
                return ExitCode::FAILURE;
            }
        }
    }
    let root = match project_root_for("vendor") {
        Ok(r) => r,
        Err(c) => return c,
    };
    match packages::vendor(&root, locked) {
        Ok(()) => {
            chezzi::outln!(
                "vendored dependencies into {}",
                root.join("vendor").display()
            );
            ExitCode::SUCCESS
        }
        Err(msg) => {
            chezzi::errln!("chezzi vendor: {msg}");
            ExitCode::FAILURE
        }
    }
}

/// `chezzi init [dir]` — scaffold a new Chezzi project. `dir` defaults to the current directory;
/// it (and any parents) are created if missing. Refuses to clobber an existing `chezzi.toml`;
/// keeps any other file already present.
fn cmd_init(args: &[String]) -> ExitCode {
    let mut dir: Option<String> = None;
    for arg in args {
        match arg.as_str() {
            other if other.starts_with("--") => {
                chezzi::errln!("chezzi init: unknown flag '{other}'");
                return ExitCode::FAILURE;
            }
            other if dir.is_none() => dir = Some(other.to_string()),
            _ => {
                chezzi::errln!("chezzi init: unexpected extra argument");
                return ExitCode::FAILURE;
            }
        }
    }
    let dir = dir.unwrap_or_else(|| ".".to_string());
    let path = std::path::Path::new(&dir);
    match scaffold_project(path) {
        Ok(report) => {
            chezzi::outln!("chezzi: scaffolded a new project in {}", path.display());
            chezzi::outln!(
                "  chezzi.toml          project manifest (entrypoint = \"src.main:main\" — drives bare `chezzi run`)"
            );
            match report.main {
                Scaffolded::Created => chezzi::outln!(
                    "  src/main.chz         entry script  — run with: chezzi run (from {dir}). NOTE `chezzi run {dir}/src/main.chz` runs the file's TOP LEVEL only, so it will NOT call main()",
                ),
                Scaffolded::Kept => chezzi::outln!(
                    "  src/main.chz         kept — a file was already here, left untouched (init never overwrites)"
                ),
            }
            match report.main_test {
                Scaffolded::Created => chezzi::outln!(
                    "  src/main_test.chz    example test   — run with: chezzi test {}",
                    dir
                ),
                Scaffolded::Kept => chezzi::outln!(
                    "  src/main_test.chz    kept — a file was already here, left untouched (init never overwrites)"
                ),
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            chezzi::errln!("chezzi init: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Whether `write_if_absent` created a file or found one already there. `init` never overwrites a
/// file it did not create (W8-24).
#[derive(Debug, PartialEq)]
enum Scaffolded {
    Created,
    Kept,
}

/// Which scaffold files `scaffold_project` created vs. found already present.
#[derive(Debug)]
struct ScaffoldReport {
    main: Scaffolded,
    main_test: Scaffolded,
}

/// Write `body` to `path` only if `path` does not already exist. The single `create_new` open is the
/// atomic guard against the TOCTOU race an `exists()`-then-`write` would have; no caller may
/// reintroduce that race.
fn write_if_absent(path: &std::path::Path, body: &str) -> Result<Scaffolded, String> {
    use std::io::Write;
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
    {
        Ok(mut f) => {
            f.write_all(body.as_bytes())
                .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
            Ok(Scaffolded::Created)
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(Scaffolded::Kept),
        Err(e) => Err(format!("cannot write {}: {e}", path.display())),
    }
}

/// Write the scaffold for a new project into `dir`: a `chezzi.toml` manifest, `src/main.chz`, and an
/// example `src/main_test.chz`. Creates `dir` (and parents) if needed; refuses on an existing
/// `chezzi.toml` (the directory is already a project) and keeps any other file that is already there.
/// Pure filesystem work — this is the unit-testable core behind `cmd_init`. The manifest's
/// `[project] entrypoint` is written ACTIVE (`"src.main:main"` — module path + `:function`), so a
/// freshly-init'd project runs with a bare `chezzi run`, which calls `main` directly (no trailing call
/// in the source needed; see `manifest::parse` + `resolve_entrypoint`).
fn scaffold_project(dir: &std::path::Path) -> Result<ScaffoldReport, String> {
    use std::fs;

    fs::create_dir_all(dir)
        .map_err(|e| format!("cannot create directory '{}': {e}", dir.display()))?;

    let manifest = dir.join("chezzi.toml");
    let manifest_taken = || {
        format!(
            "chezzi.toml already exists in {}; not overwriting (refusing to clobber an existing project)",
            dir.display()
        )
    };
    if manifest.exists() {
        return Err(manifest_taken());
    }

    // Project name: the target dir's basename (canonicalized, so "." resolves to the current
    // directory's own name). Falls back to "app" only when the path can't be canonicalized or has
    // no basename (e.g. the filesystem root). Control chars are stripped and TOML metacharacters
    // (`\` and `"`) escaped so an odd-but-legal dir name can never produce a malformed manifest.
    let raw = dir
        .canonicalize()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "app".to_string());
    let escaped: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    let name = if escaped.is_empty() {
        "app".to_string()
    } else {
        escaped
    };

    let manifest_body = format!(
        "# chezzi.toml — project manifest.\n\
         #\n\
         # This file is BOTH a project ROOT MARKER (module resolution walks up for it; see\n\
         # docs/reference/spec/ \"Imports & module resolution\") AND a parsed manifest. The toolchain reads\n\
         # `[project]` keys: `entrypoint` is what a bare `chezzi run` executes — a dotted module\n\
         # path, optionally suffixed with `:function` to call that function directly after the\n\
         # module loads (swap which function runs by editing the part after the colon). Without a\n\
         # `:function` suffix the module's top-level runs instead. `name`/`version` are project\n\
         # metadata. Unknown keys/sections are ignored.\n\
         \n\
         [project]\n\
         name = \"{name}\"\n\
         version = \"0.1.0\"\n\
         entrypoint = \"src.main:main\"   # → src/main.chz, calls `main`; run with a bare `chezzi run`\n",
    );
    if write_if_absent(&manifest, &manifest_body)? == Scaffolded::Kept {
        return Err(manifest_taken());
    }

    // Fetched dependencies are a cache, never source. `chezzi vendor` makes the portable copy.
    let gitignore = dir.join(".gitignore");
    if !gitignore.exists() {
        fs::write(
            &gitignore,
            "# fetched Chezzi dependencies (run `chezzi vendor` to commit them instead)\n.chezzi/\n",
        )
        .map_err(|e| format!("cannot write {}: {e}", gitignore.display()))?;
    }

    let src = dir.join("src");
    fs::create_dir_all(&src).map_err(|e| format!("cannot create {}: {e}", src.display()))?;

    let main_chz = "# src/main.chz — program entry.\n\
        #\n\
        # chezzi.toml's `entrypoint = \"src.main:main\"` calls `main` for you after this module\n\
        # loads, so no trailing `main()` call is needed (see docs/reference/syntax/ \"9b. Program entry\").\n\
        # Swap the function a bare `chezzi run` invokes by editing the part after the `:`. Run a\n\
        # *file* directly (`chezzi run src/main.chz`) and it is scripting-style: top-level only.\n\
        \n\
        fn main() {\n\
        \x20   print(\"Hello from Chezzi!\")\n\
        }\n";
    let main_path = src.join("main.chz");
    let main = write_if_absent(&main_path, main_chz)?;

    let test_chz = "# src/main_test.chz — example test.\n\
        #\n\
        # `chezzi test` discovers every test in *_test.chz files (see docs/reference/syntax/ \"9c\").\n\
        # Run it with:  chezzi test .\n\
        \n\
        test \"arithmetic\" {\n\
        \x20   assert 1 + 1 == 2\n\
        }\n\
        \n\
        test \"strings\" {\n\
        \x20   assert \"a\" + \"b\" == \"ab\", \"string concat\"\n\
        }\n";
    let test_path = src.join("main_test.chz");
    let main_test = write_if_absent(&test_path, test_chz)?;

    Ok(ScaffoldReport { main, main_test })
}

/// Embedded language documentation, keyed by topic. Each topic is the chapter files of its folder
/// under `docs/reference/<topic>/`, in file-name order. `include_str!` paths are relative to this file
/// (`src/main.rs`). Bundling them into the binary means `chezzi docs` works anywhere (no repo
/// checkout), e.g. piping the full reference to an LLM. `tests/doc_fences_lex.rs` fails if a chapter
/// file is not listed here.
const DOC_TOPICS: &[(&str, &str)] = &[
    (
        "spec",
        concat!(
            include_str!("../docs/reference/spec/01-overview-and-features.md"),
            "\n",
            include_str!("../docs/reference/spec/02-imports.md"),
            "\n",
            include_str!("../docs/reference/spec/03-semantics-and-conversions.md"),
            "\n"
        ),
    ),
    (
        "syntax",
        concat!(
            include_str!("../docs/reference/syntax/01-lexical-and-literals.md"),
            "\n",
            include_str!("../docs/reference/syntax/02-variables-and-types.md"),
            "\n",
            include_str!("../docs/reference/syntax/03-operators-and-functions.md"),
            "\n",
            include_str!("../docs/reference/syntax/04-function-values-and-control-flow.md"),
            "\n",
            include_str!("../docs/reference/syntax/05-structs.md"),
            "\n",
            include_str!("../docs/reference/syntax/06-generics.md"),
            "\n",
            include_str!("../docs/reference/syntax/07-protocols.md"),
            "\n",
            include_str!("../docs/reference/syntax/08-protocol-hooks.md"),
            "\n",
            include_str!("../docs/reference/syntax/09-enums-and-match.md"),
            "\n",
            include_str!("../docs/reference/syntax/10-errors.md"),
            "\n",
            include_str!("../docs/reference/syntax/11-testing-and-entry.md"),
            "\n",
            include_str!("../docs/reference/syntax/12-strings.md"),
            "\n",
            include_str!("../docs/reference/syntax/13-concurrency.md"),
            "\n",
            include_str!("../docs/reference/syntax/14-imports.md"),
            "\n",
            include_str!("../docs/reference/syntax/15-ffi.md"),
            "\n",
            include_str!("../docs/reference/syntax/16-macros.md"),
            "\n",
            include_str!("../docs/reference/syntax/17-native-decls.md"),
            "\n",
            include_str!("../docs/reference/syntax/18-function-macros.md"),
            "\n"
        ),
    ),
    (
        "concurrency",
        concat!(
            include_str!("../docs/reference/concurrency/01-model.md"),
            "\n",
            include_str!("../docs/reference/concurrency/02-channel.md"),
            "\n",
            include_str!("../docs/reference/concurrency/03-shared-and-timers.md"),
            "\n",
            include_str!("../docs/reference/concurrency/04-cancel.md"),
            "\n",
            include_str!("../docs/reference/concurrency/05-blocking-tasks.md"),
            "\n"
        ),
    ),
];

/// The topics, in order, that make up the `llms` bundle (`chezzi docs` with no topic): the essentials
/// an LLM needs to write correct Chezzi — language overview, full syntax, the generated stdlib
/// reference and the concurrency model.
const LLMS_BUNDLE: &[&str] = &["spec", "syntax", "std", "concurrency"];

fn doc_topic(name: &str) -> Option<&'static str> {
    DOC_TOPICS
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, body)| *body)
}

/// The body of one bundle topic: hand-written chapters come from [`DOC_TOPICS`], `std` is generated
/// from the embedded stdlib ASTs.
fn doc_body(name: &str) -> Option<String> {
    if name == "std" {
        return Some(chezzi::docgen::render_bundle());
    }
    doc_topic(name).map(str::to_string)
}

/// Build the text `chezzi docs <topic>` prints, or a ready-to-print error message. Pure (no I/O) so
/// it is unit-testable. Topics:
/// - `llms` / `all` → the full reference bundle (every topic in `LLMS_BUNDLE`).
/// - `topics` / `list` / `--list` → the available topics and generated stdlib pages.
/// - `std` / `stdlib` → the generated stdlib index; `std.<module>` → one generated module page.
/// - `<topic>` → that one embedded language chapter. Unknown topic / any flag → `Err`.
fn render_docs(topic: &str) -> Result<String, String> {
    match topic {
        "llms" | "all" => {
            let mut out = format!(
                "# Chezzi language reference (generated by `chezzi docs`)\n\
                 # The complete language + library reference, concatenated for LLM consumption.\n\
                 # Sections: {}.\n\n",
                LLMS_BUNDLE.join(", ")
            );
            for name in LLMS_BUNDLE {
                let body = doc_body(name).expect("bundle topic must be embedded or generated");
                out.push_str(&format!("# ===== Chezzi reference: {name} =====\n\n"));
                out.push_str(&body);
                out.push('\n');
            }
            Ok(out)
        }
        "topics" | "list" | "--list" => {
            let mut out = String::from("available docs topics:\n");
            for (name, _) in DOC_TOPICS {
                out.push_str(&format!("    {name}\n"));
            }
            out.push_str("    std      generated standard library reference (index; alias: stdlib)\n");
            out.push_str(&format!(
                "    llms     full reference bundle ({})\n",
                LLMS_BUNDLE.join(" + ")
            ));
            out.push_str("    topics   this list\n\ngenerated stdlib pages (`chezzi docs <page>`):\n");
            for name in chezzi::docgen::page_names() {
                out.push_str(&format!("    {name}\n"));
            }
            Ok(out)
        }
        "std" | "stdlib" => Ok(chezzi::docgen::render_index()),
        other if other.starts_with("std.") => chezzi::docgen::render_topic(other).ok_or_else(|| {
            format!(
                "chezzi docs: unknown stdlib page '{other}'\nvalid pages: {}",
                chezzi::docgen::page_names().join(", ")
            )
        }),
        other if other.starts_with("--") => Err(format!("chezzi docs: unknown flag '{other}'")),
        other => doc_topic(other).map(str::to_string).ok_or_else(|| {
            let names: Vec<&str> = DOC_TOPICS.iter().map(|(n, _)| *n).collect();
            format!(
                "chezzi docs: unknown topic '{other}'\nvalid topics: {}, std, std.<module>, llms, topics",
                names.join(", ")
            )
        }),
    }
}

/// `chezzi docs [topic]` — print embedded language documentation (see [`render_docs`]). With no
/// topic, prints the full LLM reference bundle to stdout (pipe it: `chezzi docs > chezzi-llms.txt`).
fn cmd_docs(args: &[String]) -> ExitCode {
    let topic = args.first().map(String::as_str).unwrap_or("llms");
    match render_docs(topic) {
        Ok(text) => match write_stdout(&text) {
            Ok(()) => ExitCode::SUCCESS,
            // A reader that closed the pipe early (`chezzi docs | head`, an LLM tool reading a
            // prefix) is the expected case for a bulk dump, not an error — exit clean, don't panic.
            Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
            Err(e) => {
                chezzi::errln!("chezzi docs: cannot write output: {e}");
                ExitCode::FAILURE
            }
        },
        Err(msg) => {
            chezzi::errln!("{msg}");
            ExitCode::FAILURE
        }
    }
}

/// Render a stdout write failure for a subcommand's own dump, matching `chezzi run`'s wording
/// (`src/vm/stream.rs:113` is the other owner of the `stdout closed (broken pipe)` string — a third
/// copy is a drift bug). `chezzi docs` (`cmd_docs`, above) deliberately does NOT use this: exiting 0
/// on a closed pipe is correct there, since a bulk reference dump is designed to be read as a prefix.
fn stdout_write_error(cmd: &str, e: &std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::BrokenPipe {
        format!("chezzi {cmd}: stdout closed (broken pipe)")
    } else {
        format!("chezzi {cmd}: cannot write stdout: {e}")
    }
}

/// Write `s` to stdout, surfacing the I/O error (notably `BrokenPipe`) instead of panicking like
/// `print!`. Used by `chezzi docs`, whose bundle output is designed to be piped to a reader that may
/// close early.
fn write_stdout(s: &str) -> std::io::Result<()> {
    use std::io::Write;
    let stdout = std::io::stdout();
    let mut lock = stdout.lock();
    lock.write_all(s.as_bytes())?;
    lock.flush()
}

enum CheckOutcome {
    Ok,
    Errors(Vec<checker::CheckError>),
    /// A resolve, lex, or parse error (the program never reaches the checker). `text` is the full
    /// rendered message (`ResolveError`'s `Display`, `resolve error (path:line:col): ...` when a path
    /// resolved) used for plain-text output; `message` is the clean message body (no Display prefix,
    /// with any `in module 'X':` attribution) used for `--errors=json` so its shape matches
    /// type-error JSON. `span` (not a bare `line`/`col` pair) is carried so `--errors=json` can name
    /// the file too — `report_fatal` builds a real [`checker::CheckError`] from it instead of
    /// synthesizing `Span { file: 0, .. }`.
    Fatal {
        text: String,
        message: String,
        span: lexer::Span,
    },
}

/// Resolve the module graph, then type-check it, normalizing each failure mode. A resolve, lex, or
/// parse failure (in the entry or any imported module) is `Fatal`; type errors are `Errors`.
///
/// `root` pins the module-graph root (the "one root per run" invariant): the bare-`chezzi run`
/// manifest path passes `Some(root)` so the checker resolves imports against the SAME root the VM
/// will run against; `None` (explicit `chezzi run FILE`) derives it by walking up from the file.
/// Returns the outcome, the pass's non-fatal warnings (empty on a `Fatal`, which never reaches the
/// checker), and a `Span::file` id → source path table (same shape as `vm::RunError::files`) so a
/// caller can attribute every diagnostic's `file` key without re-deriving the module graph. The fourth
/// element is the checked graph with the tables of its check, present exactly when the outcome is `Ok` (TICKET-255: `chezzi run`
/// hands both to the VM instead of building and checking again).
fn type_check(
    path: &str,
    root: Option<&std::path::Path>,
    entry_fn: EntryGate<'_>,
    entry_source: Option<String>,
) -> TypeChecked {
    // Resolve + desugar + type-check on the dedicated front-end stack: the recursive AST walkers can
    // overflow the caller's (main-thread) stack on a deep-but-valid AST — see `chezzi::on_frontend_stack`.
    let path = path.to_string();
    let root = root.map(|r| r.to_path_buf());
    let owned = match entry_fn {
        EntryGate::Named(f) => Some(f.to_string()),
        EntryGate::FromManifest | EntryGate::Script => None,
    };
    let script = matches!(entry_fn, EntryGate::Script);
    chezzi::on_frontend_stack(move || {
        let gate = match (&owned, script) {
            (Some(f), _) => EntryGate::Named(f),
            (None, true) => EntryGate::Script,
            (None, false) => EntryGate::FromManifest,
        };
        type_check_inner(&path, root.as_deref(), gate, entry_source)
    })
}

/// Which entry FUNCTION a static check must hold this file's declarations to — the three CLI shapes,
/// spelled out so a caller cannot land in the wrong one by passing `None` and meaning two things.
///
/// The gate exists because the manifest's `entrypoint = "mod:fn"` declares a call the runtime makes
/// BY NAME at arity zero. It is a property of the PROJECT (Go rejects a `func main` with parameters
/// at build time), so a static check of the entry module reports it — but only where that call
/// actually happens.
#[derive(Clone, Copy)]
enum EntryGate<'a> {
    /// Bare `chezzi run` — the manifest entrypoint function it already resolved.
    Named(&'a str),
    /// `chezzi check <file>` and the editor/LSP: derive it from the project manifest, so a static
    /// check of the declared entry module reports a `main` the project cannot start.
    FromManifest,
    /// `chezzi run <file>` — SCRIPT mode: the file's top level runs and no function is invoked, so
    /// the gate must not fire. It fired here for one commit, and a project whose `main` took a
    /// witness could no longer run its own entry file as a script at all.
    Script,
}

fn type_check_inner(
    path: &str,
    root: Option<&std::path::Path>,
    entry_fn: EntryGate<'_>,
    entry_source: Option<String>,
) -> TypeChecked {
    let entry = std::path::Path::new(path);
    // M24 — the manifest-entrypoint gate reaches EVERY consumer that checks this file, not just bare
    // `chezzi run` (which passes the name it already resolved). `chezzi check src/main.chz` used to
    // say "ok: no type errors" about a project that cannot start; the editor, which calls
    // `check_graph` through the same one derivation, showed nothing. What the caller must NOT be
    // able to do is land in that arm by accident — see [`EntryGate::Script`].
    let derived = match entry_fn {
        EntryGate::FromManifest => manifest::entry_fn_for(entry),
        EntryGate::Named(_) | EntryGate::Script => None,
    };
    let entry_fn = match entry_fn {
        EntryGate::Named(f) => Some(f),
        EntryGate::FromManifest | EntryGate::Script => derived.as_deref(),
    };
    // Dependencies are resolved once per project root, and only when a manifest is there: a
    // standalone script keeps the old single-root behavior. `packages::load` never fetches, so a
    // missing checkout is a clean "run chezzi fetch" fatal here, not a network call from `check`.
    let project_root = resolver::canonical_or_abs(
        &root
            .map(|r| r.to_path_buf())
            .unwrap_or_else(|| resolver::find_root(entry)),
    );
    let package_set = match packages::load_project(&project_root) {
        Ok(set) => set,
        Err(msg) => {
            return (
                CheckOutcome::Fatal {
                    text: format!("chezzi: {msg}"),
                    message: msg,
                    span: chezzi::ast::Span::RUNTIME,
                },
                Vec::new(),
                Vec::new(),
                None,
            );
        }
    };
    let build = macro_expand::build_graph(entry, entry_source, Some(project_root), package_set);
    let graph = match build {
        Ok(g) => g,
        Err(e) => {
            // The resolve/lex/parse failure happens BEFORE a `Program` (or even a complete
            // `ModuleGraph`) exists, so there is no `Program::file_path` to consult — but the
            // resolver already attributed `e.path` at the point of failure (see
            // `resolver::ResolveError::path`), so a one-entry table is all `diags_json`'s lookup
            // needs. `e.span.file != 0` guards the synthesized/standalone sentinel (never a real id).
            let files = match (&e.path, e.span.file) {
                (Some(p), f) if f != 0 => vec![(f, p.clone())],
                _ => Vec::new(),
            };
            return (
                CheckOutcome::Fatal {
                    text: e.to_string(),
                    message: e.message.clone(),
                    span: e.span,
                },
                Vec::new(),
                files,
                None,
            );
        }
    };
    let (res, warns) = checker::check_for_compile(&graph, entry_fn);
    let (outcome, tables) = match res {
        Ok(tables) => (CheckOutcome::Ok, Some(tables)),
        Err(errs) => (CheckOutcome::Errors(errs), None),
    };
    let files: Vec<(u32, std::path::PathBuf)> = graph
        .modules
        .iter()
        .map(|m| (m.file, m.id.0.clone()))
        .collect();
    (outcome, warns, files, tables.map(|tables| (graph, tables)))
}

/// Pull the file path (first non-flag arg) and `--errors=json` out of a command's args. Returns
/// `None` (after printing a diagnostic) on a missing file or an unknown flag — the caller fails.
fn parse_file_and_flags(cmd: &str, args: &[String]) -> Option<(String, bool)> {
    let mut path = None;
    let mut json = false;
    for arg in args {
        match arg.as_str() {
            "--errors=json" => json = true,
            other if other.starts_with("--") => {
                chezzi::errln!("chezzi {cmd}: unknown flag '{other}'");
                return None;
            }
            other => {
                if path.is_none() {
                    path = Some(other.to_string());
                }
            }
        }
    }
    match path {
        Some(p) => Some((p, json)),
        None => {
            chezzi::errln!(
                "chezzi {cmd}: missing file argument\nusage: chezzi {cmd} <file.chz> [--errors=json]"
            );
            None
        }
    }
}

/// Reject a path that reached us through a **lossy** argv decode (W7-6).
///
/// `OsStr::to_string_lossy` is NOT injective: every invalid byte becomes `U+FFFD`, so the raw path
/// `sc\xffipt.chz` and a real file literally named `sc\u{FFFD}ipt.chz` decode to the same string. A
/// path selects *which code runs*, so silently opening the alias would be strictly worse than the
/// rc=101 host panic `args_os()` replaced — it would run a different program and exit 0. Argv and env
/// values surfaced to Chezzi as `str` stay lossy (they select nothing); a path does not.
///
/// ponytail: refusing is the v1 ceiling — running a genuinely non-UTF-8-named script needs `OsString`
/// threaded through the resolver and module graph, its own milestone (W7-6).
fn reject_lossy_path(path: &str) -> bool {
    if path.contains('\u{FFFD}') {
        chezzi::errln!(
            "chezzi: cannot use '{path}' as a path — it contains U+FFFD, which is how a non-UTF-8 \
             argument decodes, so it may not name the file you meant"
        );
        return true;
    }
    false
}

fn read_source(path: &str) -> Option<String> {
    if reject_lossy_path(path) {
        return None;
    }
    match std::fs::read_to_string(path) {
        Ok(s) => Some(s),
        Err(e) => {
            chezzi::errln!("chezzi: cannot read '{path}': {e}");
            None
        }
    }
}

/// The source path a diagnostic's `Span::file` id names, or `None` for `0` / an id the table
/// doesn't carry (a synthesized span, or a `Fatal` whose resolver-side attribution came back empty).
/// Mirrors `vm::op::Program::file_path` / `vm::format_trace`'s `path_for`: `files` is small and
/// unsorted, so this scans rather than indexes — the same "MUST scan" rule applies here too (ids are
/// DFS pre-order, `files` here is deps-first post-order via `graph.modules`).
fn path_for(files: &[(u32, std::path::PathBuf)], file: u32) -> Option<&std::path::Path> {
    if file == 0 {
        return None;
    }
    files
        .iter()
        .find(|(f, _)| *f == file)
        .map(|(_, p)| p.as_path())
}

/// Render checker diagnostics as the `--errors=json` array. ONE renderer for both severities so an
/// error and a warning can never drift in shape — they differ only in the `severity` value.
///
/// `"file"` is OMITTED entirely when the span's id doesn't resolve in `files` (`span.file == 0`, or a
/// synthesized diagnostic) — a key that is present only sometimes is bad, but a key that CLAIMS a
/// path it hasn't got is worse: a consumer that trusts it points a squiggle at the wrong buffer.
///
/// `end_line` always equals `line` — every `Span` in this compiler is a point, there are no
/// multi-line spans. `end_col` extends over the identifier word, string literal or number literal
/// at the position (via [`chezzi::editor::word_end_col`], the SAME scanner the LSP already uses,
/// reused rather than duplicated) so an editor's squiggle covers a whole token, not just its first
/// character;
/// `word_end_col` returns a 0-based column while this JSON's `line`/`col` are 1-based, so the
/// emitted value is `word_end_col(...) + 1`. Each distinct path is read from disk AT MOST ONCE
/// (`src_cache`) to compute this; if the read fails (e.g. a native/std module with no file on disk,
/// or the file changed under us) `word_end_col` on an empty source falls through its own "not on an
/// identifier char" branch, so `end_col` comes out as `col + 1` — the same fallback the brief spells
/// out, for free, with no separate branch to keep in sync.
fn diags_json(diags: &[checker::CheckError], files: &[(u32, std::path::PathBuf)]) -> String {
    let mut src_cache: std::collections::HashMap<std::path::PathBuf, String> =
        std::collections::HashMap::new();
    let items: Vec<String> = diags
        .iter()
        .map(|d| {
            let severity = match d.severity {
                checker::Severity::Error => "error",
                checker::Severity::Warning => "warning",
            };
            let path = path_for(files, d.span.file);
            let file_key = match path {
                Some(p) => {
                    let disp = lexer::display_path(p).to_string_lossy().into_owned();
                    format!("\"file\":{},", json_string(&disp))
                }
                None => String::new(),
            };
            let end_col = match path {
                Some(p) => {
                    let src = src_cache
                        .entry(p.to_path_buf())
                        .or_insert_with(|| std::fs::read_to_string(p).unwrap_or_default());
                    editor::word_end_col(
                        lexer::strip_bom(src),
                        d.span.line as usize,
                        d.span.col as usize,
                    ) + 1
                }
                None => d.span.col + 1,
            };
            let help_key = match &d.help {
                Some(h) => format!(",\"help\":{}", json_string(h)),
                None => String::new(),
            };
            format!(
                "{{{file_key}\"line\":{},\"col\":{},\"end_line\":{},\"end_col\":{end_col},\"severity\":\"{severity}\",\"message\":{}{help_key}}}",
                d.span.line,
                d.span.col,
                d.span.line,
                json_string(&d.message)
            )
        })
        .collect();
    format!("[{}]", items.join(","))
}

/// Render one diagnostic for plain text, composed in three explicit parts (not via
/// [`checker::CheckError::render`], which also appends `help:` — composing here keeps the snippet
/// BETWEEN the one-line form and the help line, matching rustc's shape): first the one-line
/// `path:line:col: message` form (the same pieces `render` uses); then a caret snippet of the
/// source line when one is available; then a trailing `help: <h>` line when `d.help` is `Some`.
/// `cache` maps a resolved path to its already-read source (`None` when a prior read failed, so a
/// failed read is never retried); a pre-seeded entry — the entry module's own source, handed down
/// from `cmd_check`/`cmd_run` per DEC-001 rather than re-read here — never reaches the
/// `std::fs::read_to_string` fallback below.
fn render_diag(
    d: &checker::CheckError,
    files: &[(u32, std::path::PathBuf)],
    cache: &mut std::collections::HashMap<std::path::PathBuf, Option<String>>,
) -> String {
    let path = path_for(files, d.span.file);
    let pos = lexer::render_span(d.span, path);
    let kind = match d.severity {
        checker::Severity::Error => "type error",
        checker::Severity::Warning => "warning",
    };
    let mut out = format!("{kind} ({pos}): {}", d.message);
    if let Some(p) = path {
        let src = cache
            .entry(p.to_path_buf())
            .or_insert_with(|| std::fs::read_to_string(p).ok());
        if let Some(src) = src
            && let Some(snippet) = lexer::render_snippet(d.span, lexer::strip_bom(src))
        {
            out.push('\n');
            out.push_str(&snippet);
        }
    }
    if let Some(h) = &d.help {
        out.push_str("\nhelp: ");
        out.push_str(h);
    }
    out
}

/// Print non-fatal checker warnings as plain text on **stderr**. Called only in plain-text mode; in
/// `--errors=json` mode the caller folds warnings into the stdout array instead ([`diags_json`] /
/// [`report_check_errors`]) and never calls this.
///
/// Which stream/format carries a warning, per command, and why:
/// * `chezzi check` — stdout IS the diagnostic document. Machine mode: the stdout array, beside the
///   errors. Plain text: here, on stderr, above the verdict. Exactly one of the two, ever.
/// * `chezzi run` — machine mode: the stdout array, as stdout's FIRST line, ahead of the program's
///   own output. Plain text: here, on stderr, in both modes, since the program's own stdout can't
///   carry a second document.
/// * `chezzi test` — always here, on stderr, in both modes; `test`'s own JSON document
///   (`--errors=json`) is a report of test outcomes, not of checker diagnostics.
fn report_check_warnings(
    warns: &[checker::CheckError],
    files: &[(u32, std::path::PathBuf)],
    entry: Option<(&std::path::Path, &str)>,
) {
    let mut cache = seed_cache(entry);
    for w in warns {
        chezzi::errln!("{}", render_diag(w, files, &mut cache));
    }
}

/// A `render_diag` cache pre-seeded with the entry module's own source, when one is given. DEC-001:
/// the entry source is read EXACTLY ONCE by `read_source` and passed down as bytes, never re-read
/// from disk — a pipe or `/dev/stdin` returns empty on a second read, which would silently drop the
/// caret echo for a piped entry.
fn seed_cache(
    entry: Option<(&std::path::Path, &str)>,
) -> std::collections::HashMap<std::path::PathBuf, Option<String>> {
    let mut cache = std::collections::HashMap::new();
    if let Some((path, source)) = entry {
        // The KEY must be the one `render_diag` looks up: `path_for` reports the module id, which
        // the resolver built with `canonical_or_abs`. Seeding the raw CLI path instead misses for
        // every non-canonical spelling (`chezzi check bad.chz`, a named FIFO), and the miss falls
        // through to `read_to_string` — a SECOND open of a one-shot fd, which DEC-001 forbids.
        cache.insert(resolver::canonical_or_abs(path), Some(source.to_string()));
    }
    cache
}

/// Print type errors as plain text (default) or a JSON array (`--errors=json`). `warns` rides the
/// SAME json array (a machine consumer gets one document, keyed by `severity`); in plain text the
/// caller has already put them on stderr, and the trailing count stays errors-only.
fn report_check_errors(
    errs: &[checker::CheckError],
    warns: &[checker::CheckError],
    files: &[(u32, std::path::PathBuf)],
    json: bool,
    entry: Option<(&std::path::Path, &str)>,
) {
    if json {
        let all: Vec<checker::CheckError> = warns.iter().chain(errs).cloned().collect();
        chezzi::outln!("{}", diags_json(&all, files));
    } else {
        let mut cache = seed_cache(entry);
        for e in errs {
            chezzi::errln!("{}", render_diag(e, files, &mut cache));
        }
        chezzi::errln!(
            "chezzi: {} type error{}",
            errs.len(),
            if errs.len() == 1 { "" } else { "s" }
        );
    }
}

/// Report a fatal resolve/lex/parse error, preserving the `--errors=json` contract (valid JSON on
/// stdout). Plain text uses `text` (the full `ResolveError::Display` rendering — already carries the
/// `resolve error (path:line:col): ...` prefix, path included, when the resolver attributed one);
/// JSON goes through the SAME [`diags_json`] renderer as a type error, carrying the clean `message`
/// (no embedded Display prefix) and the real `span` — no more synthesizing `Span { file: 0, .. }`, so
/// a resolve/lex/parse error names its module in JSON too, exactly like a type error does.
fn report_fatal(
    text: &str,
    message: &str,
    span: lexer::Span,
    files: &[(u32, std::path::PathBuf)],
    json: bool,
    entry: Option<(&std::path::Path, &str)>,
) {
    // A compile error in code that a macro placed points at the text it came from.
    let span = span.in_copy(0);
    if json {
        // Same renderer as a type error, so `severity` is present on EVERY object a consumer can
        // receive — a schema that carries the key only sometimes is worse than one that never does.
        chezzi::outln!(
            "{}",
            diags_json(
                &[checker::CheckError::error(message.to_string(), span)],
                files
            )
        );
    } else {
        let mut cache = seed_cache(entry);
        let mut out = text.to_string();
        if let Some(path) = path_for(files, span.file) {
            let src = cache
                .entry(path.to_path_buf())
                .or_insert_with(|| std::fs::read_to_string(path).ok());
            if let Some(src) = src
                && let Some(snippet) = lexer::render_snippet(span, lexer::strip_bom(src))
            {
                out.push('\n');
                out.push_str(&snippet);
            }
        }
        chezzi::errln!("{out}");
    }
}

/// Encode a string as a JSON string literal (minimal, zero-dep — escapes what JSON requires).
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

#[cfg(test)]
mod diags_json_tests {
    use super::*;

    /// **W8-15/W8-17(a) — no file id.** A diagnostic whose `Span::file` is `0` (the
    /// synthesized/standalone sentinel — see `lexer::Span`'s own doc) must emit an object with NO
    /// `"file"` key at all, never a key claiming a path it hasn't got. This case is not reachable
    /// through the CLI in practice: every diagnostic `chezzi check` can actually produce comes off a
    /// resolved `ModuleGraph`, whose modules are ALWAYS assigned real (`1..n`) file ids by the
    /// resolver's one lex seam (`resolver::Builder::parse`'s doc comment) — a `chezzi check
    /// --errors=json` integration test cannot construct a file-less diagnostic, so this pins the
    /// renderer directly with a synthesized `Span`, the same way `resolver`'s own unit tests construct
    /// a synthetic module with `file: 0` for the identical reason (see
    /// `resolver::standalone_graph`).
    #[test]
    fn omits_file_key_when_span_file_is_zero() {
        let span = lexer::Span {
            line: 3,
            col: 5,
            file: 0,
        };
        let diags = vec![checker::CheckError::error("boom".to_string(), span)];
        let out = diags_json(&diags, &[]);
        assert!(
            !out.contains("\"file\""),
            "a file:0 (synthesized) span must not emit a `file` key, got: {out}"
        );
        // The rest of the shape is still emitted — a missing `file` key is additive-absent, not a
        // whole-object omission — with the col+1 fallback for `end_col` (no source to scan a word in).
        assert_eq!(
            out,
            "[{\"line\":3,\"col\":5,\"end_line\":3,\"end_col\":6,\"severity\":\"error\",\"message\":\"boom\"}]"
        );
    }

    /// Control case: a resolving file id DOES gain the `file` key, in the documented first position.
    #[test]
    fn emits_file_key_when_span_file_resolves() {
        let span = lexer::Span {
            line: 3,
            col: 5,
            file: 1,
        };
        let diags = vec![checker::CheckError::error("boom".to_string(), span)];
        let files = vec![(1, std::path::PathBuf::from("/nonexistent/mod.chz"))];
        let out = diags_json(&diags, &files);
        assert!(
            out.starts_with("[{\"file\":\"/nonexistent/mod.chz\","),
            "got: {out}"
        );
    }
}

#[cfg(test)]
mod init_tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    static COUNTER: AtomicU32 = AtomicU32::new(0);

    struct TmpDir(PathBuf);
    impl TmpDir {
        fn new() -> Self {
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let dir =
                std::env::temp_dir().join(format!("chezzi_init_{}_{}", std::process::id(), n));
            std::fs::create_dir_all(&dir).unwrap();
            TmpDir(dir)
        }
    }
    impl Drop for TmpDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn init_scaffolds_expected_files() {
        let d = TmpDir::new();
        let dir = d.0.join("proj");
        scaffold_project(&dir).expect("scaffold should succeed");
        assert!(dir.join("chezzi.toml").is_file(), "chezzi.toml missing");
        assert!(dir.join("src/main.chz").is_file(), "src/main.chz missing");
        assert!(
            dir.join("src/main_test.chz").is_file(),
            "src/main_test.chz missing"
        );
    }

    #[test]
    fn init_refuses_when_manifest_exists() {
        let d = TmpDir::new();
        std::fs::write(d.0.join("chezzi.toml"), "# pre-existing\n").unwrap();
        let err = scaffold_project(&d.0).expect_err("should refuse to clobber");
        assert!(
            err.contains("already exists"),
            "error should mention already exists, got: {err}"
        );
        assert!(
            !d.0.join("src/main.chz").exists(),
            "must not write project files when refusing"
        );
    }

    #[test]
    fn init_does_not_overwrite_existing_main_chz_without_manifest() {
        let d = TmpDir::new();
        std::fs::create_dir_all(d.0.join("src")).unwrap();
        std::fs::write(d.0.join("src/main.chz"), "# my precious work\n").unwrap();
        scaffold_project(&d.0).expect("scaffold should succeed");
        let contents = std::fs::read_to_string(d.0.join("src/main.chz")).unwrap();
        assert_eq!(
            contents, "# my precious work\n",
            "chezzi init overwrote an existing src/main.chz"
        );
    }

    #[test]
    fn init_keeps_existing_main_test_chz_and_writes_the_rest() {
        let d = TmpDir::new();
        std::fs::create_dir_all(d.0.join("src")).unwrap();
        std::fs::write(d.0.join("src/main_test.chz"), "# my test\n").unwrap();
        let report = scaffold_project(&d.0).expect("scaffold should succeed");
        let contents = std::fs::read_to_string(d.0.join("src/main_test.chz")).unwrap();
        assert_eq!(
            contents, "# my test\n",
            "chezzi init overwrote an existing src/main_test.chz"
        );
        assert!(d.0.join("chezzi.toml").is_file(), "chezzi.toml missing");
        assert!(d.0.join("src/main.chz").is_file(), "src/main.chz missing");
        assert_eq!(report.main, Scaffolded::Created);
        assert_eq!(report.main_test, Scaffolded::Kept);
    }

    #[test]
    fn init_writes_no_byte_over_existing_sources() {
        let d = TmpDir::new();
        std::fs::create_dir_all(d.0.join("src")).unwrap();
        std::fs::write(d.0.join("src/main.chz"), "x").unwrap();
        std::fs::write(d.0.join("src/main_test.chz"), "x").unwrap();
        scaffold_project(&d.0).expect("scaffold should succeed");
        assert_eq!(
            std::fs::metadata(d.0.join("src/main.chz")).unwrap().len(),
            1
        );
        assert_eq!(
            std::fs::metadata(d.0.join("src/main_test.chz"))
                .unwrap()
                .len(),
            1
        );
        assert!(d.0.join("chezzi.toml").is_file(), "chezzi.toml missing");
    }

    #[test]
    fn scaffolded_main_runs() {
        let d = TmpDir::new();
        scaffold_project(&d.0).expect("scaffold should succeed");
        let main = d.0.join("src/main.chz");

        // The scaffolded main.chz no longer self-calls `main` — the manifest's `:main` entrypoint
        // does. Running the FILE directly is scripting-mode (top-level only): it defines `main` but
        // prints nothing.
        let (stdout, stderr, result, _exit) =
            run::run_file_with_entry(&main, native::HostConfig::from_process(vec![]), None, None);
        assert!(
            result.is_ok(),
            "scaffolded main.chz must load; stderr:\n{stderr}"
        );
        assert!(
            !stdout.contains("Hello from Chezzi!"),
            "running the file directly must NOT call main; stdout:\n{stdout}"
        );

        // Invoking the entry function (what a bare `chezzi run` does) prints the greeting.
        let (stdout, stderr, result, _exit) = run::run_file_with_entry(
            &main,
            native::HostConfig::from_process(vec![]),
            Some("main"),
            None,
        );
        assert!(
            result.is_ok(),
            "scaffolded entry `main` must run; stderr:\n{stderr}"
        );
        assert!(
            stdout.contains("Hello from Chezzi!"),
            "scaffolded entry `main` should print the greeting; stdout:\n{stdout}"
        );

        // And run the scaffolded test file through the real `chezzi test` runner: both pass.
        let report = test_runner::run_tests(&d.0);
        assert!(
            report.passed,
            "scaffolded tests must pass; report:\n{}",
            report.text
        );
        assert!(
            report.text.contains("2 test(s): 2 passed, 0 failed"),
            "expected 2 passing tests; report:\n{}",
            report.text
        );
    }

    #[test]
    fn scaffolded_manifest_entrypoint_resolves_and_runs() {
        // A freshly-init'd project must run with a bare `chezzi run`: the manifest's active
        // `entrypoint = "src.main:main"` parses, resolves the module root-relatively to src/main.chz,
        // and the `:main` suffix calls `main` directly.
        let d = TmpDir::new();
        scaffold_project(&d.0).expect("scaffold should succeed");

        // The scaffolded manifest parses to an active `module:function` entrypoint.
        let toml = std::fs::read_to_string(d.0.join("chezzi.toml")).unwrap();
        let m = manifest::parse(&toml).expect("scaffolded manifest must parse");
        assert_eq!(
            m.entrypoint.as_deref(),
            Some("src.main:main"),
            "scaffolded manifest must write an active module:function entrypoint"
        );

        // Splits into the module path and the function name.
        let (module_path, entry_fn) =
            manifest::split_entrypoint(m.entrypoint.as_deref().unwrap()).unwrap();
        assert_eq!(module_path, "src.main");
        assert_eq!(entry_fn, Some("main"));

        // find_root_from_dir(root) → the project root (the cwd case for bare `chezzi run`).
        let root = resolver::find_root_from_dir(&d.0).expect("chezzi.toml marks the root");

        // The module path resolves root-relatively to src/main.chz.
        let entry = manifest::entrypoint_file(module_path, &root).expect("module path resolves");
        assert!(
            entry.ends_with("src/main.chz"),
            "entry: {}",
            entry.display()
        );

        // Calling the named entry function prints the greeting.
        let (stdout, stderr, result, _exit) = run::run_file_with_entry(
            &entry,
            native::HostConfig::from_process(vec![]),
            Some(entry_fn.unwrap()),
            None,
        );
        assert!(result.is_ok(), "entrypoint must run; stderr:\n{stderr}");
        assert!(
            stdout.contains("Hello from Chezzi!"),
            "entrypoint should print the greeting; stdout:\n{stdout}"
        );

        // A missing entry function is a clear error, not a silent no-op.
        let (_o, _e, result, _exit) = run::run_file_with_entry(
            &entry,
            native::HostConfig::from_process(vec![]),
            Some("nope"),
            None,
        );
        let err = result.expect_err("missing entry function must error");
        let msg = vm::format_trace(&err);
        assert!(
            msg.contains("entrypoint function `nope` not found"),
            "expected a clear not-found error; got:\n{msg}"
        );
    }

    #[test]
    fn doc_topics_are_embedded_and_nonempty() {
        // Every advertised topic resolves to non-empty embedded content.
        for (name, _) in DOC_TOPICS {
            let body = doc_topic(name).unwrap_or_else(|| panic!("topic {name} missing"));
            assert!(!body.trim().is_empty(), "topic {name} is empty");
        }
        // An unknown topic does not resolve.
        assert!(doc_topic("nope").is_none());
    }

    #[test]
    fn llms_bundle_topics_all_resolve() {
        // Every name in the bundle must be an embedded topic or the generated std page.
        for name in LLMS_BUNDLE {
            assert!(
                doc_body(name).is_some(),
                "bundle topic {name} not embedded or generated"
            );
        }
        // The bundle pulls together the language + generated library reference.
        for name in ["spec", "syntax", "std"] {
            assert!(LLMS_BUNDLE.contains(&name), "bundle should include {name}");
        }
    }

    #[test]
    fn render_docs_topics_and_bundle() {
        // A known topic returns its body; an unknown topic errors with guidance.
        assert!(render_docs("spec").unwrap().contains("Chezzi"));
        let stdlib = render_docs("std").unwrap();
        assert!(stdlib.contains("# Chezzi standard library"));
        assert!(stdlib.contains("std.math"));
        assert!(render_docs("std.map").is_err());
        assert!(
            render_docs("std.math")
                .unwrap()
                .contains("### `native fn sqrt(x: float) -> float`")
        );
        let err = render_docs("definitely-not-a-topic").unwrap_err();
        assert!(err.contains("unknown topic"), "got: {err}");
        // A flag is rejected, but `--list` is the topics alias.
        assert!(render_docs("--full").is_err());
        assert!(render_docs("--list").is_ok());
        // The listing names the topics and generated pages.
        let list = render_docs("topics").unwrap();
        assert!(list.contains("syntax") && list.contains("std.math"));
        // The default bundle stitches spec + syntax + generated stdlib together with banners.
        let bundle = render_docs("llms").unwrap();
        assert!(bundle.contains("# ===== Chezzi reference: spec ====="));
        assert!(bundle.contains("# ===== Chezzi reference: syntax ====="));
        assert!(bundle.contains("# ===== Chezzi reference: std ====="));
        assert!(bundle.contains("# ===== std.math ====="));
    }

    #[test]
    fn split_entrypoint_forms() {
        assert_eq!(
            manifest::split_entrypoint("src.main").unwrap(),
            ("src.main", None)
        );
        assert_eq!(
            manifest::split_entrypoint("src.main:main").unwrap(),
            ("src.main", Some("main"))
        );
        // The function part is ONE name: a second `:`, a `.` or padding is rejected (W14-35c —
        // `"src.e3:main:x"` used to pass validation and then fail at run time naming no file).
        for bad in ["a.b:c:d", "src.main:a.b", "src.main: main", "src.main:1x"] {
            let err = manifest::split_entrypoint(bad).unwrap_err();
            assert!(err.contains("must be a single name"), "{bad}: {err}");
        }
        // Unicode and `_` names pass, matching the lexer's identifier rule.
        assert_eq!(
            manifest::split_entrypoint("a.b:_héllo2").unwrap(),
            ("a.b", Some("_héllo2"))
        );
        // A trailing `:` with no function name is rejected (would otherwise be an empty fn name).
        let err = manifest::split_entrypoint("src.main:").unwrap_err();
        assert!(
            err.contains("must be followed by a function name"),
            "got: {err}"
        );
    }

    #[test]
    fn init_creates_missing_dir() {
        let d = TmpDir::new();
        let nested = d.0.join("a/b/c");
        scaffold_project(&nested).expect("should create nested dir");
        assert!(nested.join("chezzi.toml").is_file());
        assert!(nested.join("src/main.chz").is_file());
    }

    #[test]
    fn entrypoint_file_validates_dotted_path() {
        let root = std::path::Path::new("/proj");
        // Valid dotted path → root-relative .chz under the project root.
        assert_eq!(
            manifest::entrypoint_file("src.main", root).unwrap(),
            root.join("src/main.chz")
        );
        // Surrounding whitespace on segments is trimmed before the path is built, so a padded
        // entrypoint resolves to the same file as its trimmed form (was: `<root>/ app .chz`).
        assert_eq!(
            manifest::entrypoint_file(" app ", root).unwrap(),
            root.join("app.chz")
        );
        assert_eq!(
            manifest::entrypoint_file(" src . main ", root).unwrap(),
            root.join("src/main.chz")
        );
        // Bad forms must be REJECTED, not mangle the root path (push("") + set_extension footgun).
        // `"a. .b"` has a whitespace-only middle segment that trims to empty → still rejected.
        for bad in ["", "   ", ".", ".main", "src.main.", "src..main", "a. .b"] {
            assert!(
                manifest::entrypoint_file(bad, root).is_err(),
                "entrypoint {bad:?} should be rejected"
            );
        }
        // An embedded path separator ('/' or '\\') would resolve by accident via PathBuf::push
        // instead of the documented dotted form — reject it with a clear message.
        for bad in ["src/main", "src\\main", "a/b.c"] {
            let e = manifest::entrypoint_file(bad, root).unwrap_err();
            assert!(
                e.contains("'.' separators"),
                "entrypoint {bad:?} err should mention '.' separators, got: {e}"
            );
        }
    }

    /// `resolve_threads_env` is the parsing half of `CHEZZI_THREADS` for both `cmd_run` and
    /// `cmd_test` (task 5's fix: `test` used to silently ignore the var). Pure function, no env-var
    /// mutation, so this is race-free against every other test in this binary.
    #[test]
    fn resolve_threads_env_cases() {
        assert_eq!(super::resolve_threads_env(None), Ok(None), "unset");
        assert_eq!(super::resolve_threads_env(Some("")), Ok(None), "empty");
        assert_eq!(
            super::resolve_threads_env(Some("   ")),
            Ok(None),
            "whitespace-only"
        );
        assert_eq!(
            super::resolve_threads_env(Some("0")),
            Ok(Some(0)),
            "0 = auto"
        );
        assert_eq!(super::resolve_threads_env(Some("2")), Ok(Some(2)));
        assert_eq!(
            super::resolve_threads_env(Some(" 4 ")),
            Ok(Some(4)),
            "surrounding whitespace trimmed"
        );
        assert_eq!(
            super::resolve_threads_env(Some("nope")),
            Err("nope".to_string())
        );
        assert_eq!(
            super::resolve_threads_env(Some("-1")),
            Err("-1".to_string()),
            "negative is not a valid usize"
        );
    }
}

/// What [`type_check`] returns: outcome, warnings, file-id table, and on `Ok` the checked graph with its tables.
type TypeChecked = (
    CheckOutcome,
    Vec<checker::CheckError>,
    Vec<(u32, std::path::PathBuf)>,
    Option<(chezzi::resolver::ModuleGraph, checker::CompileTables)>,
);
