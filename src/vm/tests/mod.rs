//! VM unit tests, one file per topic; shared helpers and fixtures live here. `super::*` is the
//! `vm` module.
use super::*;

/// Assert an UNCAUGHT fault yields the expected stdout and that it actually faulted.
/// `run_capture` drops stdout on `Err`, so go through the
/// `(stdout, result)` harness directly.
#[cfg(test)]
fn assert_fault_parity(src: &str, expected_out: &str) {
    let (vm_out, vm_res) = run_program(src);
    assert!(vm_res.is_err(), "VM expected to fault, got {vm_out:?}");
    assert_eq!(vm_out, expected_out, "VM stdout");
}

/// Assert a program yields `expected`.
#[cfg(test)]
fn assert_mc_parity(src: &str, expected: &str) {
    assert_eq!(run(src), expected);
}

/// The value inside the `?v` (`Ok`) that `recv` answers, read off `vm`'s heap; panics on `!e`.
fn recv_ok(vm: &Vm, got: Value) -> Value {
    let (variant, payload) = vm
        .heap
        .get(got.as_obj().expect("recv answers an enum"))
        .as_enum()
        .expect("recv answers an enum");
    assert_eq!(
        variant,
        crate::base::op::VID_OK,
        "recv answered `!e`, not `?v`"
    );
    payload.get(0).expect("one value")
}

/// A rendezvous (cap-0) channel core (TICKET-028).
fn cap0_core() -> Arc<ChannelCore> {
    Arc::new(ChannelCore {
        cap: Some(0),
        ..Default::default()
    })
}

fn core_key(core: &Arc<ChannelCore>) -> usize {
    Arc::as_ptr(core) as usize
}

fn dl_err() -> RuntimeError {
    RuntimeError {
        message: super::deadlock::Wait::Nursery.phrase().to_string(),
        span: Span::RUNTIME,
        is_assert: false,
        is_over_memory: false,
        is_timed_out: false,
        is_panic: false,
        is_skip: false,
        met_skip: None,
    }
}

fn empty_core() -> Arc<ChannelCore> {
    Arc::new(ChannelCore::default())
}

pub(crate) fn empty_program() -> Program {
    Program {
        protos: vec![],
        literals: vec![],
        proto_home: Default::default(),
        structs: Default::default(),
        range_key: "Range".to_string(),
        recv_error_key: "RecvError".to_string(),
        try_send_error_vids: [crate::base::op::VID_NONE; 2],
        location_key: "Location".to_string(),
        // What the compiler reads from the `native fn print` declaration in `std/prelude.chz`
        // (`print_defaults_come_from_the_prelude_declaration` compares the two).
        print_defaults: [" ".to_string(), "\n".to_string()],
        protocol_defaults: Vec::new(),
        enum_methods: Default::default(),
        enum_home: Default::default(),
        providers: Default::default(),
        native_methods: Default::default(),
        native_home: Default::default(),
        variants: Default::default(),
        variants_by_id: Vec::new(),
        struct_names: Vec::new(),
        struct_widths: Vec::new(),
        any_eq_hook: false,
        hooks_struct: Vec::new(),
        hooks_enum: Vec::new(),
        schema_types: Default::default(),
        modules: vec![],
        field_ic_sites: 0,
        method_ic_sites: 0,
        methods: Default::default(),
        task_entry: 0,
        cffi_defs: vec![],
        tests: vec![],
        nested_tests: Default::default(),
        assert_texts: vec![],
    }
}

fn mk_fiber(task_index: usize) -> Fiber {
    Fiber {
        ctx: CtxBox::default(),
        state: FiberState::Ready,
        task_index,
        scope_id: 0,
        span: Span::RUNTIME,
        resume_native: None,
        pending: None,
        fault_park: None,
        park_site: None,
        park_deadline: None,
        timer_wait: None,
        cut: None,
        cancel_unwind_faulted: false,
    }
}

/// An UNSTARTED fiber (`Pending`) — what `inject`/`seed` require so `run_one_fiber` runs the task
/// body via `start_task` (a `Ready` fiber is treated as a resume and runs no body).
fn mk_pending_fiber(task_index: usize) -> Fiber {
    let task = PendingCall::Call {
        callee: Value::nil(),
        args: Vec::new(),
        span: Span::RUNTIME,
    };
    Fiber {
        ctx: CtxBox::unlisted(FiberCtx {
            start: Some(task),
            ..FiberCtx::default()
        }),
        state: FiberState::Pending,
        task_index,
        scope_id: 0,
        span: Span::RUNTIME,
        resume_native: None,
        pending: None,
        fault_park: None,
        park_site: None,
        park_deadline: None,
        timer_wait: None,
        cut: None,
        cancel_unwind_faulted: false,
    }
}

fn mk_sched(total: usize) -> MnSched {
    mk_sched_with(total, Arc::new(AtomicBool::new(false)))
}

/// [`mk_sched`] with the sched's own cancel flag.
fn mk_sched_with(total: usize, cancel: Arc<AtomicBool>) -> MnSched {
    // 4 worker slots by default — enough for the multi-`wid` steal tests; single-worker tests
    // just use `wid` 0.
    // `mem_cap` 0 = the `--max-heap` cap off, which is what every fixture here wants.
    let sched = MnSched::new(total, 4, cancel, dl_err(), 0);
    // The test thread drives the fixture (its sends, wakes and takes) as a running task does: it
    // is one awake task of the run's count, so a fiber it parks never reads as every task asleep.
    sched.quiesce.awake.task_started(1);
    sched
}

/// Run `src` from a temp entry file (a real graph resolve, so `import … from
/// std.concurrency` pulls the embedded module), for the caller to assert against a literal
/// expected. Asserts the run itself was clean.
#[cfg(test)]
fn pmap_both(tag: &str, src: &str) -> String {
    let entry = write_temp_chz(tag, src);
    let (out, _e, res, _c) = run_file(&entry);
    let _ = std::fs::remove_file(&entry);
    assert!(res.is_ok(), "faulted: {res:?}");
    out
}

/// Compile + run a program through the module graph, returning the populated parent `Vm` (its last
/// `module_objs` entry holds the entry's top-level globals). Mirrors the live load path so a worker
/// reconstructs a real graph.
fn ran_program(src: &str) -> Vm {
    let program = crate::compiler::compile_source(src).expect("compile");
    let mut vm = Vm::new(Arc::new(program));
    vm.run().expect("run");
    vm
}

/// Run a program to completion, returning its stdout (panics on runtime error).
fn run(src: &str) -> String {
    run_capture(src).unwrap_or_else(|e| panic!("unexpected runtime error: {e}"))
}

/// Run a program expected to fail; return the runtime error message.
fn run_err(src: &str) -> String {
    match run_capture(src) {
        Ok(out) => panic!("expected a runtime error, got output: {out:?}"),
        Err(e) => err_text(&e),
    }
}

/// A fault as a driver prints it, minus paths and frames: the message, then for a deadlock each
/// blocked task's `task k: <wait> at <site>` line.
fn err_text(e: &RunError) -> String {
    let mut s = e.message.clone();
    for line in crate::vm::deadlock::render(&e.blocked, &[]) {
        s.push('\n');
        s.push_str(&line);
    }
    s
}

/// The one deadlock header (plan 2026-11-17): every task of the run is blocked.
pub(super) const DEADLOCK_HEADER: &str = "deadlock: every task is blocked";

/// A fault that may be a deadlock report: its message, its site, its listing and its text as a
/// driver prints it. Every driver's [`RunError`] is.
pub(super) trait Report {
    fn parts(&self) -> (&str, Span, Vec<super::deadlock::BlockedTask>, String);
}

impl Report for RunError {
    fn parts(&self) -> (&str, Span, Vec<super::deadlock::BlockedTask>, String) {
        (
            &self.message,
            self.span,
            self.blocked.clone(),
            format_trace(self),
        )
    }
}

/// Assert `e` is the run's one deadlock report (plan 2026-11-17): the header, sited at task 1's
/// wait, and every blocked task as `(wait, line)` in listing order (pre-order, a task before the
/// tasks it spawned; main is task 1; `Executor` jobs after every run task; joins listed).
pub(super) fn assert_deadlock(e: &impl Report, tasks: &[(&str, u32)]) {
    let (message, span, listed, text) = e.parts();
    let got: Vec<(String, u32)> = listed.into_iter().map(|t| (t.wait, t.span.line)).collect();
    let want: Vec<(String, u32)> = tasks.iter().map(|&(w, l)| (w.to_string(), l)).collect();
    assert!(
        message == DEADLOCK_HEADER && got == want && want.first().map(|t| t.1) == Some(span.line),
        "want `{DEADLOCK_HEADER}` at line {:?} listing {want:?}\ngot at {span:?}: {text}",
        want.first().map(|t| t.1),
    );
}

/// Run a program and return its stdout, for the caller to assert against a literal expected.
fn run_parity(src: &str) -> String {
    run_capture(src).expect("vm run")
}

impl MnSched {
    /// M1.5 — [`MnSched::take_runnable`] for a unit test: a fresh fixture `Vm` that holds no GC
    /// token is the caller, so each wait runs with no door.
    pub(super) fn take_runnable_unattached(&self, wid: usize, tick: u64, scope_id: usize) -> Take {
        let mut vm = Vm::new(Arc::new(empty_program()));
        self.take_runnable(&mut vm, wid, tick, scope_id)
    }
}

fn take_run(s: &MnSched) -> Fiber {
    // tick=1 → not a periodic-global-check schedule, so the normal own-local-then-global order
    // applies (what the existing unit tests assert).
    match s.take_runnable_unattached(0, 1, 0) {
        Take::Run(f, _) => f,
        Take::Stop => panic!("expected a runnable fiber, got Stop"),
    }
}

/// D5 test helper: write a Chezzi source to a uniquely-named temp `.chz` file and return its path
/// (so `run_file_with` resolves `import std.*` through the real module graph, unlike
/// `compile_module_standalone`). The caller removes it after the run.
fn write_temp_chz(tag: &str, src: &str) -> std::path::PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("chezzi_{tag}_{}_{seq}.chz", std::process::id()));
    std::fs::write(&path, src).expect("write temp .chz");
    path
}

/// Every production source file of the VM: the `.rs` files directly in `src/vm/` except the test
/// modules (each in-file `#[cfg(test)] mod NAME { .. }` block is removed), as `(file name, text)` in name order. A source-text rule reads these, so a code move
/// between VM files cannot carry a pattern out of the rule's sight.
fn vm_sources() -> Vec<(String, String)> {
    let dir = crate::native::std_embed::checkout_root().join("src/vm");
    let mut out: Vec<(String, String)> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "rs"))
        .map(|p| {
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            let text = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {name}: {e}"));
            // Production code only: each inline `#[cfg(test)] mod NAME { .. }` block is removed.
            (name, strip_inline_test_mods(&text))
        })
        .filter(|(name, _)| !name.ends_with("tests.rs"))
        .collect();
    out.sort();
    assert!(
        out.iter().any(|(n, _)| n == "mod.rs"),
        "src/vm/mod.rs not found"
    );
    out
}

/// `text` without its inline test modules: each `#[cfg(test)]` + `mod NAME {` block, through the
/// first line that starts with `}` at column 0 (its closing brace). A `mod NAME;` declaration stays.
fn strip_inline_test_mods(text: &str) -> String {
    let mut out = String::new();
    let mut skipping = false;
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        if skipping {
            if line.starts_with('}') {
                skipping = false;
            }
            continue;
        }
        let opens_test_mod = line == "#[cfg(test)]"
            && lines
                .peek()
                .is_some_and(|next| next.starts_with("mod ") && next.trim_end().ends_with('{'));
        if opens_test_mod {
            lines.next();
            skipping = true;
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

mod assert_text;
mod autodrain;
mod channels;
mod defaults_witness;
mod executor_cut;
mod executor_std;
mod extern_mnsched;
mod gc_door;
mod goldens_display;
mod host_nursery;
mod lang_basics;
mod panic_wait;
mod parity;
mod perf_guards;
mod pipes_snapshots;
mod sched_unit;
mod sched_wake;
mod spawn_cancel;
mod worker_vm;
