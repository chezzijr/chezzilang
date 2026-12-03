//! Module resolver (M4.5): turns an entry `.chz` file into a parsed, ordered dependency graph.
//!
//! Pure filesystem + dotted-path logic — it does **not** type-check or run. The checker, compiler,
//! and VM consume the same [`ModuleGraph`] so they agree on what gets loaded and in what
//! order.
//!
//! Resolution rules (see `docs/reference/spec/` §"Imports & module resolution"):
//!   1. Take the entry `.chz`. Walk *up* for `chezzi.toml` → that dir is the project root.
//!      None found → the entry's own dir is root. (Kills Python's run-relative import footgun.)
//!   2. `std.*` is reserved → its SOURCE comes from [`std_source`]: `$CHEZZI_STD` (dev override,
//!      exclusive) if set, else the stdlib BAKED INTO the binary ([`std_embed`]). Never the build
//!      machine's checkout — an installed `chezzi` has no source tree.
//!   3. `a.b.c` → `<root>/a/b/c.chz`. No `./` relative imports.
//!   4. Import cycles are a clean error (Go-style), not lazy resolution.

use crate::ast::{Import, Module, Span, StmtKind};
use crate::base::module_id::{ModuleId, ResolvedImport};
use crate::native::std_embed;
use crate::{lexer, parser};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Maximum depth of a transitive import chain before the resolver gives up with a clean diagnostic
/// instead of recursing further. The DFS `Builder::visit` recurses once per import *edge*; a
/// pathological linear chain (~8-10k modules deep) otherwise overflows the host stack and aborts the
/// process (SIGABRT). The limit MUST be safe on the *smallest* stack this recursion runs on — not
/// just the 8MB main thread used by `check`/`run`, but the **~2MB default tokio worker** the LSP
/// resolves on (`chezzi-lsp` → `editor::diagnostics` → `build_graph_with_entry_source`, no
/// `thread_stack_size` override), **and** debug builds whose per-frame stack use is ~3-5x a release
/// frame. Sizing for the worst case (2MB worker × ~5KB debug frame ≈ 400 frames, less the tower-lsp
/// task future's own usage): 256 clears every build×path combo with margin (≈1.3MB debug-worst,
/// ≈256KB release) while sitting far above any real project (tens/hundreds of modules — a diamond
/// re-import dedupes via `visited` and does *not* count toward depth; a 256-deep *linear* import
/// chain is not a real program). Cycles are caught separately; this backstops the
/// acyclic-but-very-deep case only.
const MAX_IMPORT_DEPTH: usize = 256;

/// A resolution failure. `span` anchors at the offending `import` statement (or `{1,1}` for the
/// entry file itself). `module` is the dotted path being resolved, for context.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolveError {
    pub message: String,
    pub span: Span,
    pub module: Option<String>,
    /// The source file `span` is anchored in, when the builder knows it at the point of failure.
    /// `None` only when a resolve error is raised before ANY module's path is known (unreachable in
    /// practice — even the entry's own lex/parse error carries the entry's own path). Threaded through
    /// so `Display` (and `--errors=json`'s `file` key, via `CheckOutcome::Fatal`) can name the file
    /// instead of a bare `line N, col M` — a resolve/lex/parse error happens BEFORE a `Program` exists,
    /// so `Program::file_path` isn't available yet; this is that same information, sourced earlier.
    pub path: Option<PathBuf>,
}

impl std::fmt::Display for ResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "resolve error ({}): {}",
            lexer::render_span(self.span, self.path.as_deref()),
            self.message
        )
    }
}

/// A parsed module plus its resolved imports.
#[derive(Debug, Clone)]
pub struct LoadedModule {
    pub id: ModuleId,
    /// Dotted path (`["core","db"]`); empty for the entry module.
    pub dotted: Vec<String>,
    pub ast: Module,
    /// The module's [`Span::file`] id (never 0; a std file has a fixed id, see `STD_FILE_IDS`), stamped into every span this module's
    /// source lexed to. Distinct per module — that is what makes the checker→compiler side-table
    /// keys injective across the graph (`docs/contributing/gaps.md` W7-49). Kept here so a diagnostic can map a
    /// span's `file` back to a module label.
    pub file: u32,
    pub imports: Vec<ResolvedImport>,
    /// `Some(name)` for a **native** std module (`std.math`/`std.io`/`std.os`, M6c): a virtual
    /// module with no `.chz` file, whose members are Rust `NativeFn`s injected by each engine.
    /// `None` for an ordinary file-backed module.
    pub native: Option<&'static str>,
}

impl LoadedModule {
    /// ROOT REDESIGN — whether this is a stdlib module (`std.*`, file-backed OR native). Its exported
    /// types (`Ref`, `Iterator`, the FFI widths, `Match`/`Response`) are RESERVED/NATIVE: they are NOT
    /// module-keyed (they keep their bare name, resolvable bare wherever the std module is imported), so
    /// the qualification pre-pass skips std modules exactly like the synthetic native ones.
    pub fn is_std(&self) -> bool {
        self.native.is_some() || is_std_file(&self.dotted, &self.id.0)
    }

    /// Human label for messages: the dotted name, or the file stem for the entry.
    pub fn label(&self) -> String {
        if self.dotted.is_empty() {
            self.id
                .0
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "<entry>".to_string())
        } else {
            self.dotted.join(".")
        }
    }
}

/// TICKET-255 — the name of the prelude struct every module sees. The one spelling the resolver, checker and
/// compiler share.
pub const RANGE_STRUCT: &str = "Range";
/// The prelude struct `Channel.recv` returns on a closed, drained channel; the VM builds it.
pub const RECV_ERROR_STRUCT: &str = "RecvError";
/// The prelude struct `Error.origin` answers with (`Some(Location(line, col, file))`); the VM builds it.
pub const LOCATION_STRUCT: &str = "Location";

/// One struct of `std.prelude` that every module sees with no `import` line.
pub struct PreludeStruct {
    pub name: &'static str,
    /// TICKET-255 — the words whose presence in a non-prelude source marks the graph as able to
    /// build this struct ([`PreludeUse::named_in`]).
    pub words: &'static [&'static str],
}

/// The structs of `std.prelude` that every module sees with no `import` line: the one list the
/// resolver's implicit import ([`prelude_struct_import`]) and the
/// TICKET-255 method gate ([`PreludeUse`]) read. `RecvError` is built by `Channel.recv`, so a
/// `recv` in the source (a call or a `wait:` recv arm) uses it. `Location` is built by `origin()`.
pub const PRELUDE_STRUCTS: [PreludeStruct; 3] = [
    PreludeStruct {
        name: RANGE_STRUCT,
        words: &[RANGE_STRUCT],
    },
    PreludeStruct {
        name: RECV_ERROR_STRUCT,
        words: &[RECV_ERROR_STRUCT, "recv"],
    },
    PreludeStruct {
        name: LOCATION_STRUCT,
        words: &[LOCATION_STRUCT],
    },
];

/// TICKET-255 — which [`PRELUDE_STRUCTS`] a graph can build, by position in that list, and whether
/// it names a bodied method of a prelude `native struct` (`int.from`). The checker and the compiler
/// skip the method bodies of every prelude struct the graph does not use, and the bodied
/// native-struct methods when it names none of them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PreludeUse([bool; PRELUDE_STRUCTS.len()], bool);

impl PreludeUse {
    /// Every prelude struct used: the test graph ([`standalone_graph`]) and a run of the prelude itself.
    pub const ALL: Self = Self([true; PRELUDE_STRUCTS.len()], true);

    /// The prelude structs whose [`PreludeStruct::words`] `source` holds, and whether its tokens
    /// read a bodied prelude native-struct method ([`prelude_native_body_names`]) as a member
    /// (`words.members`): such a method is reached only through a member path (`int.from(x)`,
    /// `T.from(x)`, `?.from`), and `from` alone is the import keyword.
    fn named_in(source: &str, words: &Words) -> Self {
        Self(
            PRELUDE_STRUCTS.map(|p| p.words.iter().any(|w| source.contains(w))),
            prelude_native_body_names()
                .iter()
                .any(|n| words.members.binary_search(n).is_ok()),
        )
    }

    /// True when the graph names a bodied method of a prelude `native struct`.
    pub fn uses_native_bodies(&self) -> bool {
        self.1
    }

    /// Record a use of prelude struct `name`.
    pub fn mark(&mut self, name: &str) {
        for (used, p) in self.0.iter_mut().zip(&PRELUDE_STRUCTS) {
            *used |= p.name == name;
        }
    }

    /// Add every use `other` records.
    fn add(&mut self, other: Self) {
        for (used, o) in self.0.iter_mut().zip(other.0) {
            *used |= o;
        }
        self.1 |= other.1;
    }

    /// True when prelude struct `name` is used.
    pub fn uses(&self, name: &str) -> bool {
        self.0
            .iter()
            .zip(&PRELUDE_STRUCTS)
            .any(|(used, p)| *used && p.name == name)
    }

    /// The names of the prelude structs not used.
    pub fn unused(&self) -> Vec<&'static str> {
        self.0
            .iter()
            .zip(&PRELUDE_STRUCTS)
            .filter(|(used, _)| !**used)
            .map(|(_, p)| p.name)
            .collect()
    }
}

/// The whole dependency graph: modules in load order (dependencies first, entry last).
#[derive(Debug, Clone)]
pub struct ModuleGraph {
    pub entry: ModuleId,
    pub modules: Vec<LoadedModule>,
    /// TICKET-255 — the one answer to "can this graph build prelude struct X" for each of
    /// [`PRELUDE_STRUCTS`]. X is used when a module other than the prelude holds one of its words in
    /// its source, when the entry IS the prelude, or (for `Range`) when `desugar::run` walks a range
    /// literal that is not a counting-loop iterand. For an unused X, the checker and the compiler
    /// skip the bodies of its prelude methods.
    pub prelude_used: PreludeUse,
    /// TICKET-265 — per file id, the top-level fns of a std module that the program does not reach
    /// ([`unreached_std_fns`]). Desugar, the checker and the compiler skip their bodies; each reads
    /// its module's entry through [`ModuleGraph::fn_skips`].
    pub skipped_fns: HashMap<u32, SkippedFns>,
    /// The member names every module's source spells after `.` / `?.` (`IdentWords::members`).
    /// A std protocol default is checked and compiled only when its name is here: no source names
    /// it, so no call can reach it. `None` for a graph built without source text (the test entry
    /// points and [`standalone_graph`]), where every default is kept.
    pub spelled_members: Option<HashSet<String>>,
}

/// TICKET-265 — the top-level fns of one std module that the program does not reach. The one owner
/// of the test "desugar, the checker and the compiler skip the body of this top-level fn":
/// [`SkippedFns::skips`]. A reader takes its module's set from [`ModuleGraph::fn_skips`].
#[derive(Debug, Clone, Default)]
pub struct SkippedFns(HashSet<String>);

impl SkippedFns {
    /// True when the body of top-level fn `name` is skipped.
    pub fn skips(&self, name: &str) -> bool {
        self.0.contains(name)
    }
}

/// TICKET-265 — the std module whose `parse` fn `json.decode[T]` calls by name.
pub const JSON_MODULE: &[&str] = &["std", "json"];
/// TICKET-265 — the fn of [`JSON_MODULE`] that the compiler calls for `json.decode[T]`. The program
/// never spells it, so the reach set roots it.
pub const JSON_DECODE_PARSE: &str = "parse";

/// The runtime key of the prelude struct `name` (one of [`PRELUDE_STRUCTS`]): the struct of that name
/// graph module 0 declares. Module 0 is the prelude (the resolver visits it first), and a std type
/// keeps its bare name. The test-only standalone graph has one module, which carries the prelude's
/// declaration.
pub fn prelude_struct_key(graph: &ModuleGraph, name: &str) -> String {
    user_type_keys(graph)
        .into_iter()
        .find(|k| k.module == 0 && k.name == name)
        .map_or_else(|| name.to_string(), |k| k.key)
}

impl ModuleGraph {
    /// TICKET-255 — the prelude structs whose method bodies the checker skips in `lm`: the unused
    /// ones when `lm` is the prelude, else none (the struct, fields and signatures stay).
    pub fn skipped_prelude_structs(&self, lm: &LoadedModule) -> Vec<&'static str> {
        if lm.dotted == ["std", "prelude"] {
            self.prelude_used.unused()
        } else {
            Vec::new()
        }
    }

    /// True when `lm` is the prelude and the graph names none of its bodied native-struct methods
    /// ([`PreludeUse::uses_native_bodies`]): desugar, the checker and the compiler skip those bodies.
    pub fn skips_prelude_native_bodies(&self, lm: &LoadedModule) -> bool {
        lm.dotted == ["std", "prelude"] && !self.prelude_used.uses_native_bodies()
    }

    /// TICKET-265 — the top-level fns of `lm` whose bodies are skipped; empty for a module the reach
    /// set does not gate.
    pub fn fn_skips(&self, lm: &LoadedModule) -> SkippedFns {
        self.skipped_fns.get(&lm.file).cloned().unwrap_or_default()
    }

    /// TICKET-265 — true when desugar, the checker and the compiler skip the body of top-level fn
    /// `name` of `lm`.
    pub fn skips_fn_body(&self, lm: &LoadedModule, name: &str) -> bool {
        self.skipped_fns
            .get(&lm.file)
            .is_some_and(|s| s.skips(name))
    }
}

/// The NAME gate for a std protocol default: true when a source-built graph spells `.<name>`
/// somewhere ([`ModuleGraph::spelled_members`]). `reached` is `None` for a source-less test graph,
/// which has no names to scan, so this gate keeps every default. The loaded-module gate
/// (`Checker::keep_loaded_defaults`) still applies: a default whose declaring module is not in
/// the graph has no body to compile.
pub fn keeps_default(reached: Option<&HashSet<String>>, name: &str) -> bool {
    reached.is_none_or(|set| set.contains(name))
}

/// TICKET-265 — one module's identifier words; see [`crate::lexer::IdentWords`].
type Words = crate::lexer::IdentWords;

/// TICKET-265 — the top-level fns of each file-backed std module (the entry excepted) that no
/// reached code names, keyed by file id. `words` holds each module's identifiers with their lines.
///
/// 1. A word belongs to the top-level statement of its module that starts last at or before its line.
/// 2. The roots are every word of a module that is not gated, and the words of a gated module's
///    statements that are not top-level fns. [`JSON_DECODE_PARSE`] is a root of [`JSON_MODULE`].
/// 3. A word reached in module `m` reaches the gated fn of that name in `m` and in each module `m`
///    imports. The words of a reached fn are then reached in its own module.
///
/// A word is any identifier, so a field, a method or a local of the same name also reaches a fn:
/// the set can keep a fn the program never calls, and never skips one it calls.
fn unreached_std_fns(
    modules: &[LoadedModule],
    entry: &ModuleId,
    words: &HashMap<u32, Words>,
) -> HashMap<u32, SkippedFns> {
    let index: HashMap<&ModuleId, usize> = modules
        .iter()
        .enumerate()
        .map(|(i, m)| (&m.id, i))
        .collect();
    let scope: Vec<Vec<usize>> = modules
        .iter()
        .enumerate()
        .map(|(i, m)| {
            let mut s = vec![i];
            s.extend(
                m.imports
                    .iter()
                    .filter_map(|imp| index.get(&imp.target).copied()),
            );
            s
        })
        .collect();
    let gated = |m: &LoadedModule| m.native.is_none() && m.is_std() && m.id != *entry;
    // Per gated module: the start line of each top-level statement, with the fn it declares.
    let starts: Vec<Vec<(u32, Option<&str>)>> = modules
        .iter()
        .map(|m| {
            if !gated(m) {
                return Vec::new();
            }
            m.ast
                .stmts
                .iter()
                .map(|s| {
                    let name = if let StmtKind::Fn(decl) = &s.kind {
                        Some(decl.name.as_str())
                    } else {
                        None
                    };
                    (s.span.line, name)
                })
                .collect()
        })
        .collect();
    let names: HashSet<&str> = starts.iter().flatten().filter_map(|(_, n)| *n).collect();
    // Per module: each gated fn not reached yet, with the words of its statement that name one.
    let mut fns: Vec<HashMap<&str, Vec<&str>>> = starts
        .iter()
        .map(|s| {
            s.iter()
                .filter_map(|(_, n)| n.map(|n| (n, Vec::new())))
                .collect()
        })
        .collect();
    let mut queue: Vec<(usize, &str)> = Vec::new();
    for (i, m) in modules.iter().enumerate() {
        // A word reaches only a gated fn of a module in scope.
        if scope[i].iter().all(|&s| fns[s].is_empty()) {
            continue;
        }
        if let Some(ws) = words.get(&m.file) {
            for (line, range) in &ws.at {
                let w = &ws.text[range.clone()];
                if !names.contains(w) {
                    continue;
                }
                let at = starts[i].partition_point(|(l, _)| l <= line);
                match at.checked_sub(1).and_then(|k| starts[i][k].1) {
                    Some(name) => fns[i].entry(name).or_default().push(w),
                    None => queue.push((i, w)),
                }
            }
        }
        if gated(m) && m.dotted == JSON_MODULE {
            queue.push((i, JSON_DECODE_PARSE));
        }
    }
    let mut seen: Vec<HashSet<&str>> = vec![HashSet::new(); modules.len()];
    while let Some((i, w)) = queue.pop() {
        if !seen[i].insert(w) {
            continue;
        }
        for &s in &scope[i] {
            if let Some(body) = fns[s].remove(w) {
                queue.extend(body.into_iter().map(|b| (s, b)));
            }
        }
    }
    modules
        .iter()
        .zip(fns)
        .filter(|(_, f)| !f.is_empty())
        .map(|(m, f)| {
            let names = f.into_keys().map(str::to_string).collect();
            (m.file, SkippedFns(names))
        })
        .collect()
}

/// What gives a module global its slot (see [`module_global_binds`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GlobalSource {
    Import,
    Fn,
    /// A `native fn` the runtime injects by name into a hybrid native module (`std.fs`'s `_exists`).
    Native,
    Extern,
    /// A top-level `let` binder; `line` is the `let`'s source line.
    Let {
        line: u32,
    },
}

/// THE one list of the names a module binds as run-time globals, in slot order: imports (the alias,
/// else the last path segment or the member), then in source order each top-level `fn`, each injected
/// `native fn` of a hybrid native module (`native` names the module), each `extern` fn, then every
/// top-level `let` binder. A module binds each name once (`GlobalBinding::clashes`); a `from` member
/// is listed exactly when its home module lists it (`holds_slot`, answered by
/// [`graph_global_binds`]). The compiler, the checker and `Vm::bind_import` read this list.
pub fn module_global_binds(
    imports: &[ResolvedImport],
    stmts: &[crate::ast::Stmt],
    native: Option<&str>,
    holds_slot: &dyn Fn(&ResolvedImport, &str) -> bool,
) -> Vec<(String, GlobalSource)> {
    let mut out = Vec::new();
    for imp in imports {
        match &imp.import {
            Import::Module { path, alias, .. } => {
                let name = alias
                    .clone()
                    .unwrap_or_else(|| path.last().cloned().unwrap_or_default());
                out.push((name, GlobalSource::Import));
            }
            // The resolver never resolves a variant import.
            Import::Variants { .. } => {}
            Import::From { names, .. } => {
                for (member, alias) in names {
                    if !holds_slot(imp, member) {
                        continue;
                    }
                    out.push((
                        alias.clone().unwrap_or_else(|| member.clone()),
                        GlobalSource::Import,
                    ));
                }
            }
        }
    }
    for stmt in stmts {
        if let StmtKind::Fn(decl) = &stmt.kind {
            out.push((decl.name.clone(), GlobalSource::Fn));
        }
        // W7-8 — only names the runtime injects (`native_members`): a `native ctor` is not
        // first-class.
        if let Some(nat) = native
            && let StmtKind::Native(d) = &stmt.kind
            && d.kind == crate::ast::NativeKind::Fn
            && crate::native::native_members(nat)
                .iter()
                .any(|(n, _, _)| *n == d.name)
        {
            out.push((d.name.clone(), GlobalSource::Native));
        }
        if let StmtKind::Extern { fns, .. } = &stmt.kind {
            for ef in fns {
                out.push((ef.name.clone(), GlobalSource::Extern));
            }
        }
    }
    for stmt in stmts {
        if let StmtKind::Let { target, .. } = &stmt.kind {
            for name in target.binder_names() {
                out.push((
                    name,
                    GlobalSource::Let {
                        line: stmt.span.line,
                    },
                ));
            }
        }
    }
    out
}

/// Does the slot list `home` of a module hold `member`? The one answer to "does this `from` import
/// bind a run-time value": `module_global_binds` and the checker's `bind_import` both ask it of the
/// import's HOME module, never of the importer, whose own `fn` or other import may bind the name.
pub fn home_holds(home: &[(String, GlobalSource)], member: &str) -> bool {
    home.iter().any(|(n, _)| n == member)
}

/// The slot list of every module of `graph`, in `graph.modules` order (dependencies first, the entry
/// last; an import cycle is a resolver error). A `from` member holds a slot exactly when its home
/// module's list holds it, so a type-only import holds none.
pub fn graph_global_binds(graph: &ModuleGraph) -> Vec<Vec<(String, GlobalSource)>> {
    let mut out: Vec<Vec<(String, GlobalSource)>> = Vec::with_capacity(graph.modules.len());
    for (i, lm) in graph.modules.iter().enumerate() {
        let binds = {
            let holds = |imp: &ResolvedImport, member: &str| -> bool {
                let t = graph
                    .modules
                    .iter()
                    .position(|m| m.id == imp.target)
                    .expect("an import targets a graph module");
                let Some(home) = out.get(t) else {
                    unreachable!("graph modules are deps first: module {t} is not below module {i}")
                };
                home_holds(home, member)
            };
            module_global_binds(&lm.imports, &lm.ast.stmts, lm.native, &holds)
        };
        out.push(binds);
    }
    out
}

/// TICKET-253 — the import no one wrote that gives every module but the prelude the
/// [`PRELUDE_STRUCTS`]: `import Range, RecvError, Location from std.prelude`, with `prelude` the
/// prelude's id.
pub fn prelude_struct_import(prelude: ModuleId) -> ResolvedImport {
    ResolvedImport {
        target: prelude,
        import: Import::From {
            path: vec!["std".to_string(), "prelude".to_string()],
            names: PRELUDE_STRUCTS.map(|p| (p.name.to_string(), None)).to_vec(),
            name_spans: vec![Span::NOWHERE; PRELUDE_STRUCTS.len()],
        },
        span: Span::NOWHERE,
    }
}

/// The one-module graph of the test entry points that take a parsed module (`checker::check`,
/// `compiler::compile_module_standalone`): `stmts` as the entry `<main>` (file 0), after the
/// always-linked prelude as [`build_graph`] loads it (read once per process). The entry imports
/// what a real entry imports implicitly ([`prelude_struct_import`]). With no source text to read
/// names from, every prelude body is kept ([`PreludeUse::ALL`], no skipped fn).
#[cfg(any(test, feature = "test-api"))]
pub fn standalone_graph(stmts: &[crate::ast::Stmt]) -> ModuleGraph {
    static PRELUDE: std::sync::OnceLock<LoadedModule> = std::sync::OnceLock::new();
    let prelude = PRELUDE.get_or_init(|| {
        let graph = build_graph_with_entry_source(Path::new("<main>.chz"), Some(String::new()))
            .expect("the always-linked prelude resolves");
        graph
            .modules
            .into_iter()
            .find(|m| m.dotted == ["std", "prelude"])
            .expect("a graph links the prelude")
    });
    let id = ModuleId(PathBuf::from("<main>"));
    ModuleGraph {
        entry: id.clone(),
        prelude_used: PreludeUse::ALL,
        skipped_fns: HashMap::new(),
        spelled_members: None,
        modules: vec![
            prelude.clone(),
            LoadedModule {
                id,
                dotted: Vec::new(),
                ast: Module {
                    stmts: stmts.to_vec(),
                },
                file: 0,
                imports: vec![prelude_struct_import(prelude.id.clone())],
                native: None,
            },
        ],
    }
}

/// One user type's identity key (see [`user_type_keys`]).
pub struct UserTypeKey {
    /// The declaring module's index in `graph.modules`.
    pub module: usize,
    pub name: String,
    /// `<module-key>::Name`.
    pub key: String,
    /// A protocol (no runtime layout) rather than a struct, enum or alias.
    pub is_protocol: bool,
}

/// THE one derivation of a user type's identity key, `<module-key>::Name` over [`module_keys`]: every
/// struct, enum, alias and protocol declared in a user module. Std and native modules declare none
/// here (their types keep their bare names). The checker keys all of them; the compiler keys the
/// three kinds with a runtime layout.
pub fn user_type_keys(graph: &ModuleGraph) -> Vec<UserTypeKey> {
    let mkeys = module_keys(graph);
    let mut out = Vec::new();
    for (idx, lm) in graph.modules.iter().enumerate() {
        if lm.native.is_some() || lm.is_std() {
            continue;
        }
        for s in &lm.ast.stmts {
            let (name, is_protocol) = if let StmtKind::Struct { name, .. }
            | StmtKind::Enum { name, .. }
            | StmtKind::TypeAlias { name, .. } = &s.kind
            {
                (name, false)
            } else if let StmtKind::Protocol { name, .. } = &s.kind {
                (name, true)
            } else {
                continue;
            };
            out.push(UserTypeKey {
                module: idx,
                name: name.clone(),
                key: format!("{}::{name}", mkeys[idx]),
                is_protocol,
            });
        }
    }
    out
}

/// ROOT REDESIGN — the canonical, per-module identity prefix used to qualify EVERY user
/// struct/enum/variant/type-alias runtime key (`<module-key>::<Name>`). The single source of truth
/// for the checker, compiler, and VM, so they derive byte-identical keys.
///
/// Each module's key starts from its [`LoadedModule::label`] (the dotted path for an imported
/// module, the file stem for the entry — so the entry gets a real, non-empty key and a key is never
/// the malformed `::Name`). Because two modules' labels can collide (an entry file `geo.chz` whose
/// stem equals a one-segment import `geo`, or two like-named files in different dirs), any duplicate
/// label is made unique by appending `#<idx>` (the module's graph index). Graph order is
/// deterministic, so this tiebreak is stable across runs. Native
/// modules get a key too (harmless: they declare no user types, so it is never used to key one).
pub fn module_keys(graph: &ModuleGraph) -> Vec<String> {
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut keys = Vec::with_capacity(graph.modules.len());
    for (idx, lm) in graph.modules.iter().enumerate() {
        let label = lm.label();
        let count = seen.entry(label.clone()).or_insert(0);
        // First module with this label keeps the bare label; any later duplicate is disambiguated by
        // its graph index — deterministic because graph order is fixed.
        let key = if *count == 0 {
            label
        } else {
            format!("{label}#{idx}")
        };
        *count += 1;
        keys.push(key);
    }
    keys
}

/// Walk up from `entry`'s directory looking for `chezzi.toml`; that dir is the project root. None
/// found → the entry's own directory.
pub fn find_root(entry: &Path) -> PathBuf {
    let start = entry.parent().unwrap_or_else(|| Path::new("."));
    let mut dir = Some(start);
    while let Some(d) = dir {
        if d.join("chezzi.toml").is_file() {
            return d.to_path_buf();
        }
        dir = d.parent();
    }
    start.to_path_buf()
}

/// Walk up from `start` itself (typically the current working directory) looking for `chezzi.toml`;
/// that dir is the project root. Returns `None` if no marker is found up to the filesystem root.
///
/// Unlike [`find_root`] (which begins at an entry file's *parent*), this begins AT `start` — the
/// no-file `chezzi run` case, where the project root may BE the cwd.
pub fn find_root_from_dir(start: &Path) -> Option<PathBuf> {
    let mut dir = Some(start);
    while let Some(d) = dir {
        if d.join("chezzi.toml").is_file() {
            return Some(d.to_path_buf());
        }
        dir = d.parent();
    }
    None
}

/// The stdlib directory: `$CHEZZI_STD` if set, else the compile-time `<crate>/std`.
///
/// This is a PATH, used for ModuleIds, diagnostics, [`path_under_std_root`]'s entry backstop and the
/// manifest entrypoint — **not** the source of truth for a `std.*` module's TEXT. That is
/// [`std_source`]: an installed binary reads its stdlib from the embedded copy, because the
/// compile-time `<crate>/std` path belongs to the BUILD machine's checkout and need not exist.
pub fn std_root() -> PathBuf {
    match std_override_root() {
        Some(p) => p,
        None => crate::native::std_embed::checkout_root().join("std"),
    }
}

/// `$CHEZZI_STD`, if it is set to something usable. An **empty** value counts as unset: an exported-
/// but-empty var is routine in CI/Docker (`ENV CHEZZI_STD=`), and honouring it would resolve the
/// stdlib against the CWD and then hard-fail, since the override is exclusive.
fn std_override_root() -> Option<PathBuf> {
    let raw = std::env::var_os("CHEZZI_STD")?;
    if raw.is_empty() {
        return None;
    }
    Some(PathBuf::from(raw))
}

/// Why [`std_source`] produced no text.
#[derive(Debug)]
pub enum StdMiss {
    /// Not a `std.*` path — the caller does its ordinary project-root disk read.
    NotStd,
    /// A `std.*` module that does not exist (in the embedded stdlib).
    NoSuchModule,
    /// `$CHEZZI_STD` is set and reading the module out of THAT tree failed. Carries the path and the
    /// IO error: the override tree is user-supplied, so it is the likely bug and the only actionable
    /// thing to print. Never collapse this into `NoSuchModule` — the module exists, the override lied.
    OverrideRead { path: PathBuf, err: std::io::Error },
}

/// The SOURCE of a `std.*` module, by dotted path (`["std","concurrency","collection"]`).
///
/// Priority: **`$CHEZZI_STD` (exclusive) → the embedded stdlib** ([`std_embed`]). The env override is
/// a deliberate "use THIS tree" — when set, an absent file is a hard miss, never a silent fall-back to
/// the baked-in copy (mixing two stdlib versions is worse than a clean error). With it unset the
/// binary is self-contained: `cargo install`ing `chezzi` and then deleting the checkout keeps every
/// `import std.*` working.
///
/// Keyed off the DOTTED path the callers already hold, so there is no path arithmetic and no
/// canonicalization step that would fail when the source tree is absent.
pub fn std_source(dotted: &[String]) -> Result<String, StdMiss> {
    if dotted.first().map(String::as_str) != Some("std") {
        return Err(StdMiss::NotStd);
    }
    let rel = format!("{}.chz", dotted[1..].join("/"));
    match std_override_root() {
        Some(root) => {
            let path = root.join(&rel);
            std::fs::read_to_string(&path).map_err(|err| StdMiss::OverrideRead { path, err })
        }
        None => std_embed::lookup(&rel)
            .map(str::to_string)
            .ok_or(StdMiss::NoSuchModule),
    }
}

/// The diagnostic for a [`StdMiss`] that isn't [`StdMiss::NotStd`]. Under `$CHEZZI_STD` it names the
/// override path + the real IO error; otherwise it says the module isn't in the stdlib — and never
/// prints `std_embed::checkout_root()`, which is the BUILD machine's checkout and means nothing to
/// someone running an installed binary.
fn std_miss_message(dotted: &[String], miss: &StdMiss) -> String {
    match miss {
        StdMiss::OverrideRead { path, err } => format!(
            "cannot find module '{}' (looked for {} — $CHEZZI_STD is set, so ONLY that tree is \
             searched, not the stdlib built into this binary): {err}",
            dotted_label(dotted),
            path.display()
        ),
        StdMiss::NotStd | StdMiss::NoSuchModule => format!(
            "cannot find module '{}' (no such module in the stdlib)",
            dotted_label(dotted)
        ),
    }
}

/// The one "is this a std file" rule: its dotted path starts with `std`, or its file lives under
/// [`std_root`] (a std file checked/run AS THE ENTRY has an empty dotted path, yet its body relies
/// on stdlib auto-privilege). [`LoadedModule::is_std`] and `Resolver::parse` both read it.
fn is_std_file(dotted: &[String], path: &Path) -> bool {
    dotted.first().map(String::as_str) == Some("std") || path_under_std_root(path)
}

/// Whether `p` lives under the stdlib directory ([`std_root`]). Used so a std file checked/run as the
/// ENTRY (with no dotted import path) is still recognised as stdlib. Canonicalizes both sides so a
/// relative entry path (`std/foo.chz`) and an absolute `std_root` compare correctly; a path that
/// fails to canonicalize (e.g. a synthetic/native id) is conservatively NOT under the std root.
fn path_under_std_root(p: &Path) -> bool {
    match (p.canonicalize(), std_root().canonicalize()) {
        (Ok(pc), Ok(rc)) => pc.starts_with(&rc),
        _ => false,
    }
}

/// Map a dotted import path to a filesystem path. `std.*` resolves under `std_root`; everything
/// else under `project_root`. The file is **not** required to exist (the std case intentionally
/// resolves to an absent file in M4.5 — content arrives in M6).
pub fn module_file(path: &[String], project_root: &Path, std_root: &Path) -> PathBuf {
    let (base, segs): (&Path, &[String]) = if path.first().map(String::as_str) == Some("std") {
        (std_root, &path[1..])
    } else {
        (project_root, path)
    };
    let mut p = base.to_path_buf();
    for seg in segs {
        p.push(seg);
    }
    p.set_extension("chz");
    p
}

/// Build the dependency graph rooted at `entry`: read, lex, and parse the entry and every
/// transitively imported module; detect cycles; return modules in a stable load order
/// (dependencies before dependents — reverse-postorder DFS, entry last).
pub fn build_graph(entry: &Path) -> Result<ModuleGraph, ResolveError> {
    build_graph_impl(entry, None, None)
}

/// Like [`build_graph`], but the module-graph **root** is supplied explicitly instead of being
/// derived by walking up from the entry file. This enforces the "one root per run" invariant for the
/// bare-`chezzi run` manifest-entrypoint path: the CLI computes the root ONCE (the manifest that
/// declared the entrypoint, found by walking up from the cwd) and reuses it here so every `import`
/// resolves against the SAME root that located the entry file — never a nested `chezzi.toml` the
/// entry file happens to sit under. The explicit `chezzi run FILE` path passes `None` (unchanged:
/// root = nearest marker walking up from the file). `std.*` still resolves under [`std_root`]
/// regardless of the project root.
pub fn build_graph_with_root(entry: &Path, root: PathBuf) -> Result<ModuleGraph, ResolveError> {
    build_graph_impl(entry, None, Some(root))
}

/// Like [`build_graph`], but the **entry** module's source may be supplied directly (`Some`) instead
/// of being read from disk — every *imported* module still resolves from disk as usual. This lets the
/// LSP type-check the live, possibly-unsaved editor buffer while cross-module imports resolve against
/// the on-disk project, faithfully mirroring `chezzi check` (resolve → desugar → check_graph) and so
/// avoiding the single-module-check bare-key-vs-module-key pitfall. `None` reads the entry from disk
/// and is byte-for-byte equivalent to the old `build_graph`.
pub fn build_graph_with_entry_source(
    entry: &Path,
    entry_source: Option<String>,
) -> Result<ModuleGraph, ResolveError> {
    build_graph_impl(entry, entry_source, None)
}

/// Like [`build_graph_with_entry_source`], but also pins the module-graph root like
/// [`build_graph_with_root`]. The CLI needs both at once: the entry is read ONCE by
/// `main.rs::read_source` (a one-shot fd — a pipe, `/dev/stdin` — can only be read once), and bare
/// `chezzi run` also pins the root that located it.
pub fn build_graph_with_entry_source_and_root(
    entry: &Path,
    entry_source: Option<String>,
    root: Option<PathBuf>,
) -> Result<ModuleGraph, ResolveError> {
    build_graph_impl(entry, entry_source, root)
}

/// Shared body of [`build_graph`], [`build_graph_with_entry_source`], and [`build_graph_with_root`].
/// `root_override` pins the project root (the "one root per run" invariant); `None` derives it by
/// walking up from the entry file ([`find_root`], nearest-marker — the correct/conventional file-run
/// behavior). Every caller routes through the SAME [`Builder`], so cycle detection and
/// `MAX_IMPORT_DEPTH` apply identically no matter how the root was chosen.
fn build_graph_impl(
    entry: &Path,
    entry_source: Option<String>,
    root_override: Option<PathBuf>,
) -> Result<ModuleGraph, ResolveError> {
    let entry_abs = abs(entry);
    let project_root = root_override.unwrap_or_else(|| find_root(&entry_abs));
    let std_root = std_root();
    let entry_id = ModuleId(canonical_or_abs(&entry_abs));
    let entry_override = entry_source.map(|s| (entry_id.clone(), s));
    let mut b = Builder {
        project_root,
        std_root,
        visited: HashMap::new(),
        on_stack: Vec::new(),
        order: Vec::new(),
        entry_override,
        max_depth: MAX_IMPORT_DEPTH,
        file_seq: std::cell::Cell::new(STD_FILE_IDS),
        prelude_named: std::cell::Cell::new(PreludeUse::default()),
        words: std::cell::RefCell::new(HashMap::new()),
    };
    // ALWAYS-LINK std.prelude: the eight universe builtins' SIGNATURES (`ord`/`chr`/`panic`/`int`/
    // `float`/`str`/`bytes`/`bytearray`, phase 3a) are declared here as `native fn`/`native ctor` decls
    // and read by the checker as their signature source. Injected FIRST (before the entry DFS) so
    // it's checked before any module that might use those builtins in value position; import-free, so
    // it lands at the front and the entry normally ends LAST. Deduped by `visited` (a program that IS
    // std.prelude doesn't double-read). If it can't be found this fails for ALL programs — correct (a
    // misconfigured std root should surface loudly).
    // BACKSTOP: when the ENTRY file IS the always-injected prelude stub, its own visit is deduped
    // here and it does NOT land last — the entry-last reorder just below `ModuleGraph` construction
    // restores `modules.last() == entry` for that case.
    let prelude_path = ["std".to_string(), "prelude".to_string()];
    let prelude_file = module_file(&prelude_path, &b.project_root, &b.std_root);
    let prelude_id = ModuleId(canonical_or_abs(&prelude_file));
    b.visit(&prelude_id, &prelude_path, Span::RUNTIME)?;
    b.visit(&entry_id, &[], Span::RUNTIME)?;
    let mut prelude_used = if entry_id == prelude_id {
        PreludeUse::ALL
    } else {
        b.prelude_named.get()
    };
    // A prelude that is not the embedded one (`$CHEZZI_STD`) may declare other bodied methods than
    // the names the sources were read for: keep its bodies.
    if b.order.iter().any(|m| {
        m.dotted == prelude_path && native_body_names(&m.ast) != prelude_native_body_names()
    }) {
        prelude_used.1 = true;
    }
    let words = b.words.take();
    // A default is reached only through a member spelling; the union across every module also
    // covers a default called from a kept std body (and over-keeps one named in a skipped body).
    let spelled_members = words
        .values()
        .flat_map(|w| w.members.iter().cloned())
        .collect();
    let skipped_fns = unreached_std_fns(&b.order, &entry_id, &words);
    let mut graph = ModuleGraph {
        entry: entry_id,
        modules: b.order,
        prelude_used,
        skipped_fns,
        spelled_members: Some(spelled_members),
    };
    // ENTRY-LAST BACKSTOP: every positional-entry consumer (compiler `entry_idx = modules.len()-1`,
    // the VM's `entry_home() = modules.last()`) derives the entry as the FINAL module, so the
    // `modules.last() == graph.entry` invariant must hold. It normally does — the always-linked prelude
    // stub is import-free, so it precedes the entry DFS and the entry lands last. But when the ENTRY
    // file IS that stub (`chezzi run std/prelude.chz`), its own `b.visit(...)` is deduped by `visited`
    // and never appended, so the entry ends up mid-list. Restore the invariant by moving the entry
    // module to the tail (stable for all others → deps still precede dependents). Guarded on
    // `pos != len-1`, so the normal case (entry is a user file, already last) is a strict no-op — zero
    // behavior change. If `graph.entry` is somehow absent, leave the order untouched (no panic).
    // Output stays byte-identical ONLY because the always-linked stub emits no top-level output /
    // declares no test fns — re-evaluate if a side-effecting always-linked stub is ever added.
    if let Some(pos) = graph.modules.iter().position(|m| m.id == graph.entry)
        && pos != graph.modules.len() - 1
    {
        let e = graph.modules.remove(pos);
        graph.modules.push(e);
    }
    // Normalize named/default call arguments into positional ones, so the checker and the VM
    // consume an identical, already-desugared AST.
    crate::desugar::run(&mut graph).map_err(|mut e| {
        // Desugar has no `Builder` in scope to attribute a failure through — but the graph it failed
        // on is right here, fully built, so a scan by `span.file` (same rule as
        // `vm::op::Program::file_path`: ids are DFS pre-order, `modules` is deps-first post-order, so
        // this MUST scan, never index) recovers the same path a resolve/lex/parse error would have
        // carried.
        if e.path.is_none() {
            e.path = graph
                .modules
                .iter()
                .find(|m| m.file == e.span.file)
                .map(|m| m.id.0.clone());
        }
        e
    })?;
    // TICKET-180: checker->compiler tables key on `(module, NodeId)`, so a subtree desugar placed
    // twice without `ast::renumber_expr` would alias two nodes. Catch the new clone site here.
    #[cfg(debug_assertions)]
    for lm in &graph.modules {
        if let Some((id, span)) = crate::ast::duplicate_ids(&lm.ast).first() {
            panic!("internal: duplicate AST node id {id} at {span:?}");
        }
    }
    Ok(graph)
}

struct Builder {
    project_root: PathBuf,
    std_root: PathBuf,
    /// Fully emitted modules (dedup / run-once parse).
    visited: HashMap<ModuleId, ()>,
    /// Modules currently being processed (cycle detection), with their dotted labels.
    on_stack: Vec<(ModuleId, Vec<String>)>,
    order: Vec<LoadedModule>,
    /// Monotonic source of [`LoadedModule::file`] ids. A `Cell` because `parse` runs from `&self`
    /// contexts; the first module lexed gets 1, so 0 stays the synthesized/standalone sentinel.
    file_seq: std::cell::Cell<u32>,
    /// TICKET-255 — the prelude structs whose words a non-prelude module's source holds. Feeds
    /// [`ModuleGraph::prelude_used`].
    prelude_named: std::cell::Cell<PreludeUse>,
    /// TICKET-265 — each parsed module's identifier words with their lines ([`lexer::ident_words`]),
    /// keyed by file id. Feeds [`ModuleGraph::skipped_fns`].
    words: std::cell::RefCell<HashMap<u32, Words>>,
    /// If set, `(entry_id, source)` — the entry module reads from this string instead of disk.
    entry_override: Option<(ModuleId, String)>,
    /// Import-chain depth backstop (see [`MAX_IMPORT_DEPTH`]). Fielded so tests can inject a tiny
    /// limit and exercise the guard with trivial recursion (the cargo test-harness worker thread
    /// has a much smaller stack than the 8MB main thread — see `parser::MAX_DEPTH`).
    max_depth: usize,
}

impl Builder {
    /// The path of the module whose import loop we are currently inside — `on_stack.last()`, the
    /// SAME lookup every `importer` (dotted-label) computation already does, just the path half of
    /// the same pair. Every `ResolveError` raised while resolving an import (cannot-find-module,
    /// cycle, too-deep, reserved-namespace, std-miss) is anchored at `import_span`, whose `file` is
    /// always this module's — the on-stack top, never the not-yet-pushed target — so this is the ONE
    /// path a caller in that position ever needs (`docs/contributing/gaps.md` W8-15/W8-17a).
    fn importer_path(&self) -> Option<PathBuf> {
        self.on_stack.last().map(|(id, _)| id.0.clone())
    }

    /// The cycle + dedup + depth prologue every module load shares (normal [`visit`] AND file-backed
    /// [`visit_native_file`] — a native `std/*.chz` can `import`, so it needs the same guards or a
    /// native↔native cycle would push a dependent before its dependency and later index-panic in the
    /// VM). Returns `Ok(true)` when the module is already fully loaded (caller returns early), `Ok(false)`
    /// to proceed, or a cycle/too-deep `Err`. Must run BEFORE the module is pushed to `on_stack`.
    fn enter_module_guard(
        &self,
        id: &ModuleId,
        dotted: &[String],
        import_span: Span,
    ) -> Result<bool, ResolveError> {
        // Cycle: this module is already on the active DFS stack.
        if let Some(pos) = self.on_stack.iter().position(|(sid, _)| sid == id) {
            let mut chain: Vec<String> = self.on_stack[pos..]
                .iter()
                .map(|(_, d)| dotted_label(d))
                .collect();
            chain.push(dotted_label(dotted));
            return Err(ResolveError {
                message: format!("import cycle: {}", chain.join(" -> ")),
                span: import_span,
                module: Some(dotted_label(dotted)),
                path: self.importer_path(),
            });
        }
        // Already loaded (e.g. via the other arm of a diamond).
        if self.visited.contains_key(id) {
            return Ok(true);
        }
        // Depth backstop: a pathological acyclic-but-very-deep chain would otherwise recurse until
        // the host stack overflows and the process aborts (SIGABRT). Placed AFTER the cycle and
        // visited checks so a cycle at the limit still reports as a cycle and a deduped diamond node
        // returns early without tripping the guard — this bounds DEPTH (`on_stack.len()` = active
        // ancestors), not breadth. Attributed to the offending import like the cycle/missing arms.
        if self.on_stack.len() >= self.max_depth {
            let importer: Vec<String> = self
                .on_stack
                .last()
                .map(|(_, d)| d.clone())
                .unwrap_or_default();
            return Err(ResolveError {
                message: prefix(
                    &importer,
                    format!("import chain too deep (exceeds {})", self.max_depth),
                ),
                span: import_span,
                module: Some(dotted_label(dotted)),
                path: self.importer_path(),
            });
        }
        Ok(false)
    }

    fn visit(
        &mut self,
        id: &ModuleId,
        dotted: &[String],
        import_span: Span,
    ) -> Result<(), ResolveError> {
        if self.enter_module_guard(id, dotted, import_span)? {
            return Ok(());
        }

        // The dotted path of the module that contains the failing `import` statement (empty for an
        // entry-level import). For the cannot-find-module path below, the TARGET is not yet on the
        // stack (its push is later), so `on_stack.last()` is the importing parent — exactly the
        // module whose `line N` the diagnostic refers to. Attributes the error like parse/type errors.
        let importer: Vec<String> = self
            .on_stack
            .last()
            .map(|(_, d)| d.clone())
            .unwrap_or_default();
        let source = match &self.entry_override {
            // The entry buffer is supplied in-memory (live LSP doc); imports still resolve normally.
            Some((oid, osrc)) if oid == id => osrc.clone(),
            // `std.*` (incl. the always-linked prelude/ref) reads from `$CHEZZI_STD` or the EMBEDDED
            // stdlib — never the build machine's checkout, which an installed binary does not have.
            _ => match std_source(dotted) {
                Ok(src) => src,
                // A std module that doesn't resolve. The "looked for <path>" form below would print
                // the BUILD machine's `<checkout>/std/nope.chz`, which means nothing to the user —
                // `std_miss_message` prints the $CHEZZI_STD path + IO error when there IS one.
                Err(miss @ (StdMiss::NoSuchModule | StdMiss::OverrideRead { .. })) => {
                    return Err(ResolveError {
                        message: prefix(&importer, std_miss_message(dotted, &miss)),
                        span: import_span,
                        module: Some(dotted_label(dotted)),
                        path: self.importer_path(),
                    });
                }
                Err(StdMiss::NotStd) => {
                    std::fs::read_to_string(&id.0).map_err(|_| ResolveError {
                        message: prefix(
                            &importer,
                            format!(
                                "cannot find module '{}' (looked for {})",
                                dotted_label(dotted),
                                id.0.display()
                            ),
                        ),
                        span: import_span,
                        module: Some(dotted_label(dotted)),
                        path: self.importer_path(),
                    })?
                }
            },
        };
        // `id.0` (this module's own path), NOT `importer_path()`: a lex/parse failure here is in
        // THIS module's own source, whose `file` id `parse` is about to assign — `parse` itself has
        // no `id` in scope to attribute it (it only takes `source`/`dotted`), so the caller fills it
        // in on the way back out.
        let (ast, file) = self
            .parse(&source, dotted, is_std_file(dotted, &id.0))
            .map_err(|mut e| {
                e.path = Some(id.0.clone());
                e
            })?;
        let resolved = self.resolve_ast_imports(id, dotted, &ast)?;

        self.visited.insert(id.clone(), ());
        self.order.push(LoadedModule {
            id: id.clone(),
            dotted: dotted.to_vec(),
            ast,
            file,
            imports: resolved,
            native: None,
        });
        Ok(())
    }

    /// Resolve a module's `import` statements into [`ResolvedImport`]s, recursively visiting each
    /// target (managing the DFS `on_stack` for cycle detection). Shared by the normal file path
    /// ([`visit`]) and the file-backed native path ([`visit_native_file`]) — a native `std/*.chz` is
    /// still a real `.chz` file and may `import` like any other module.
    fn resolve_ast_imports(
        &mut self,
        id: &ModuleId,
        dotted: &[String],
        ast: &Module,
    ) -> Result<Vec<ResolvedImport>, ResolveError> {
        let imports = expand_std_namespace(self.scan_imports(ast));
        self.on_stack.push((id.clone(), dotted.to_vec()));
        let mut resolved = Vec::with_capacity(imports.len());
        // Dotted paths already bound by a synthetic full-path import (TICKET-175), so a literal
        // duplicate `import a.b` adds its full path once; the checker reports the duplicate itself.
        let mut full_paths: HashSet<String> = HashSet::new();
        for (import, span) in imports {
            let full = full_path_import(&import).filter(|f| match f {
                Import::Module { alias: Some(a), .. } => full_paths.insert(a.clone()),
                Import::Module { .. } | Import::From { .. } | Import::Variants { .. } => false,
            });
            let path = import_path(&import);
            // A native std module (`native::MODULES`) binds to a synthetic, stable id. It declares
            // its native TYPEs + fns in a real `std/<M>.chz` (the checker harvests them as the sig
            // source): load that AST while KEEPING the `native` marker, so its member values come
            // from the native registry (`native_members`). Fallible (like the always-linked
            // prelude): a missing/unparseable file is a hard error.
            if let Some(name) = crate::native::native_name(&path) {
                let target = native_id(name);
                self.visit_native_file(&target, name, &path, span)?;
                resolved.push(ResolvedImport {
                    target: target.clone(),
                    import,
                    span,
                });
                if let Some(import) = full {
                    resolved.push(ResolvedImport {
                        target,
                        import,
                        span,
                    });
                }
                continue;
            }
            // A bare `import std` is not a real module: routing it through `module_file` yields the
            // std *directory* with a `.chz` extension (`<install>/std.chz`), so it both ignores any
            // project-local `std.chz` and leaks the internal install path. Reject it up front with a
            // filesystem-agnostic diagnostic. (Submodules like `std.math` / `std.x.y` are unaffected.)
            if path.len() == 1 && path.first().map(String::as_str) == Some("std") {
                // The current module is already on the stack (pushed above), so `on_stack.last()`
                // is the module whose import loop we are in — the importer.
                let importer: Vec<String> = self
                    .on_stack
                    .last()
                    .map(|(_, d)| d.clone())
                    .unwrap_or_default();
                return Err(ResolveError {
                    message: prefix(
                        &importer,
                        "'std' is a reserved namespace (import a submodule, e.g. 'std.math')"
                            .into(),
                    ),
                    span,
                    module: Some(dotted_label(&path)),
                    path: self.importer_path(),
                });
            }
            let file = module_file(&path, &self.project_root, &self.std_root);
            let target = ModuleId(canonical_or_abs(&file));
            self.visit(&target, &path, span)?;
            resolved.push(ResolvedImport {
                target: target.clone(),
                import,
                span,
            });
            if let Some(import) = full {
                resolved.push(ResolvedImport {
                    target,
                    import,
                    span,
                });
            }
        }
        // TICKET-253: the [`PRELUDE_STRUCTS`] (`Range`, `RecvError`, `Location`) are structs of
        // `std.prelude` that every module sees with no `import` line. The one seam that makes it so:
        // each module but the prelude itself resolves the import `import Range, RecvError, Location
        // from std.prelude`, so the checker, compiler and VM carry the types through the ordinary
        // from-import path. `Span::NOWHERE` marks it as written by no one.
        if dotted != ["std".to_string(), "prelude".to_string()] {
            let prelude_path = ["std".to_string(), "prelude".to_string()];
            let file = module_file(&prelude_path, &self.project_root, &self.std_root);
            resolved.push(prelude_struct_import(ModuleId(canonical_or_abs(&file))));
        }
        self.on_stack.pop();
        Ok(resolved)
    }

    /// Emit a native std module. It carries the `native` marker (so the engines take its member
    /// values from the native registry, `native_members`) and a synthetic `<native:…>` id; its AST is
    /// the REAL `.chz` file under `std_root` (its `native struct`/`native fn` decls are the checker's
    /// SIGNATURE source). It may carry BODIED Chezzi decls (the hybrid module form) and — like any
    /// `.chz` — may itself `import` other modules (resolved via [`resolve_ast_imports`]). Fallible: a
    /// missing/unparseable file is a hard error (like the prelude).
    fn visit_native_file(
        &mut self,
        id: &ModuleId,
        name: &'static str,
        path: &[String],
        import_span: Span,
    ) -> Result<(), ResolveError> {
        let dotted: Vec<String> = name.split('.').map(str::to_string).collect();
        // Same cycle/dedup/depth guard `visit` uses — a native file may `import`, so a native↔native
        // cycle must report a clean `import cycle: …` error, NOT recurse or push a dependent ahead of
        // its dependency (which would later index-panic in the VM's `bind_import`).
        if self.enter_module_guard(id, &dotted, import_span)? {
            return Ok(());
        }
        // Same source chain as any other `std.*` module ($CHEZZI_STD → embedded): these ARE std files
        // (`std/math.chz`, `std/regex.chz`, …), so reading them off the checkout would break `import
        // std.math` on an installed binary just as surely as the pure-Chezzi modules.
        let source = std_source(path).map_err(|miss| ResolveError {
            message: prefix(&dotted, std_miss_message(&dotted, &miss)),
            span: import_span,
            module: Some(dotted_label(&dotted)),
            path: self.importer_path(),
        })?;
        // `id.0` (this native module's own synthetic `<native:…>` id), same reasoning as `visit`'s
        // `parse` call: a lex/parse failure in the file-backed native's OWN source belongs to it, not
        // the importer, and `parse` itself has no `id` to attribute it with.
        let (ast, file) = self.parse(&source, &dotted, true).map_err(|mut e| {
            e.path = Some(id.0.clone());
            e
        })?;
        // Resolve imports (pushing each dependency to `order` first) BEFORE marking visited + pushing
        // this module — mirrors `visit`, keeping the deps-first `order` invariant and letting a cycle
        // re-entry hit `enter_module_guard`'s `on_stack` check instead of the visited early-return.
        let imports = self.resolve_ast_imports(id, &dotted, &ast)?;
        self.visited.insert(id.clone(), ());
        self.order.push(LoadedModule {
            id: id.clone(),
            dotted,
            ast,
            file,
            imports,
            native: Some(name),
        });
        Ok(())
    }

    /// TICKET-255 — add the prelude-struct uses one non-prelude module's source records.
    fn note_prelude_named(&self, named: PreludeUse) {
        let mut all = self.prelude_named.get();
        all.add(named);
        self.prelude_named.set(all);
    }

    /// Lex + parse a module's source, wrapping failures with the module label (a `Span` carries a
    /// module id, not a path, so the label is still what a human reads).
    ///
    /// This is the ONE production lex seam for the module graph, and therefore where each module's
    /// [`Span::file`] id is assigned: `1..n`, never 0 (0 is reserved for synthesized / standalone
    /// single-file lexes). That id is what keeps the checker→compiler side tables injective across
    /// modules — see the [`Span`] doc and `docs/contributing/gaps.md` W7-49.
    fn parse(
        &self,
        source: &str,
        dotted: &[String],
        std_file: bool,
    ) -> Result<(Module, u32), ResolveError> {
        // An embedded std module is decoded once per process: every graph that loads it
        // takes a copy of the shared parse, under the file id the shared parse was stamped with.
        if std_file && let Some(shared) = shared_std_parse(dotted, source) {
            self.note_prelude_named(shared.prelude_named);
            self.words
                .borrow_mut()
                .insert(shared.file, shared.words.clone());
            return Ok((shared.module.clone(), shared.file));
        }
        // `Cell`, not `&mut self`: `parse` is called from `&self` contexts.
        let file = self.file_seq.get() + 1;
        self.file_seq.set(file);
        let (ast, words) = lex_and_parse(source, dotted, file, &|x: &str| {
            !std_file && module_file(&[x.to_string()], &self.project_root, &self.std_root).exists()
        })?;
        if dotted != ["std", "prelude"] {
            self.note_prelude_named(PreludeUse::named_in(source, &words));
        }
        self.words.borrow_mut().insert(file, words);
        Ok((ast, file))
    }

    fn scan_imports(&self, ast: &Module) -> Vec<(Import, Span)> {
        ast.stmts
            .iter()
            .filter_map(|s| match &s.kind {
                // A variant import names an enum of this file; there is no module to load.
                StmtKind::Import(Import::Variants { .. }) => None,
                StmtKind::Import(import) => Some((import.clone(), s.span)),
                StmtKind::Let { .. }
                | StmtKind::Assign { .. }
                | StmtKind::Fn(_)
                | StmtKind::Struct { .. }
                | StmtKind::Protocol { .. }
                | StmtKind::Enum { .. }
                | StmtKind::TypeAlias { .. }
                | StmtKind::If { .. }
                | StmtKind::For { .. }
                | StmtKind::While { .. }
                | StmtKind::Match { .. }
                | StmtKind::Return(_)
                | StmtKind::Yield(_)
                | StmtKind::Defer(_)
                | StmtKind::Parallel { .. }
                | StmtKind::Spawn(_)
                | StmtKind::Wait { .. }
                | StmtKind::Break
                | StmtKind::Continue
                | StmtKind::Pass
                | StmtKind::Extern { .. }
                | StmtKind::Native(_)
                | StmtKind::NativeStruct { .. }
                | StmtKind::NativeEnum { .. }
                | StmtKind::NativeType { .. }
                | StmtKind::Assert { .. }
                | StmtKind::Expr(_) => None,
            })
            .collect()
    }
}

/// Lex and parse one module's source into its AST and identifier words, as `ResolveError`s. The
/// graph's seam over [`parser::parse_module_source`], the ONE lex-and-parse of a module.
fn lex_and_parse(
    source: &str,
    dotted: &[String],
    file: u32,
    is_project_module: &dyn Fn(&str) -> bool,
) -> Result<(Module, Words), ResolveError> {
    parser::parse_module_source(source, file, is_project_module).map_err(|e| match e {
        parser::SourceError::Lex(e) => ResolveError {
            // `e.message`, NOT `e.to_string()`: the position is already carried on the `span`
            // below and re-rendered by the caller, so `LexError`'s own `(line, col)` prefix
            // stutters it — `resolve error (line 1, col 8): … lex error (line 1, col 8): …`.
            message: prefix(dotted, format!("lex error: {}", e.message)),
            span: Span {
                // `as u32`: 1-based source counters — cannot approach u32::MAX.
                line: e.line as u32,
                col: e.col as u32,
                file,
            },
            module: opt_label(dotted),
            // Filled in by the caller (`visit`/`visit_native_file`), which has `id` in scope —
            // `lex_and_parse` itself does not.
            path: None,
        },
        parser::SourceError::Parse(e) => ResolveError {
            // `e.message`, NOT `e.to_string()`: same reason as the lex arm above — `ParseError`'s
            // own `Display` carries its own `parse error (line N, col M): ` prefix, and the
            // position is already on `span` below, re-rendered by the caller. Using
            // `e.to_string()` here stuttered it: `resolve error (line 1, col 4): parse error
            // (line 1, col 4): expected identifier, found '('`.
            message: prefix(dotted, e.message),
            span: e.span,
            module: opt_label(dotted),
            path: None,
        },
    })
}

/// TICKET-265 — one embedded std module, decoded once per process from the build-time artifact.
struct SharedStdParse {
    module: Module,
    words: Words,
    /// The prelude structs whose words the source holds (none for the prelude).
    prelude_named: PreludeUse,
    file: u32,
}

/// The shared AST of one embedded std file, and how many times this process lexed and parsed its
/// TEXT (0 when the artifact decodes).
struct StdSlot {
    parsed: std::sync::OnceLock<Option<SharedStdParse>>,
    parses: std::sync::atomic::AtomicU32,
}

fn std_slots() -> &'static [StdSlot] {
    static SLOTS: std::sync::OnceLock<Vec<StdSlot>> = std::sync::OnceLock::new();
    SLOTS.get_or_init(|| {
        std_embed::STD_FILES
            .iter()
            .map(|_| StdSlot {
                parsed: std::sync::OnceLock::new(),
                parses: std::sync::atomic::AtomicU32::new(0),
            })
            .collect()
    })
}

/// The span file ids `1..=STD_FILES.len()` belong to the embedded std files, by position in
/// `STD_FILES`: a std module has the same id in every graph, so one parse serves them all. A module
/// parsed per graph takes the ids above them ([`Builder::file_seq`] starts here).
const STD_FILE_IDS: u32 = std_embed::STD_FILES.len() as u32;

/// The shared parse of std module `dotted`, when `source` is the embedded text of that module.
/// `None` for a non-std path, for text that differs from the embedded copy (`$CHEZZI_STD`, a live
/// buffer) and for a file that does not parse: the caller then parses `source` itself, so a lex or
/// parse error reaches the user as before.
fn shared_std_parse(dotted: &[String], source: &str) -> Option<&'static SharedStdParse> {
    if dotted.first().map(String::as_str) != Some("std") {
        return None;
    }
    let rel = format!("{}.chz", dotted[1..].join("/"));
    let index = std_embed::STD_FILES.iter().position(|(k, _)| *k == rel)?;
    let embedded = std_embed::STD_FILES[index].1;
    if embedded != source {
        return None;
    }
    shared_std_parse_at(index, dotted)
}

fn shared_std_parse_at(index: usize, dotted: &[String]) -> Option<&'static SharedStdParse> {
    let slot = &std_slots()[index];
    slot.parsed
        .get_or_init(|| {
            let source = std_embed::STD_FILES[index].1;
            let file = index as u32 + 1;
            let (module, words) = match std_embed::decode_ast(index) {
                Some(decoded) => decoded,
                None => {
                    slot.parses
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    // A std file never probes the project root: a user `Option.chz` must not
                    // turn the prelude's carrier import into a module import.
                    lex_and_parse(source, dotted, file, &|_: &str| false).ok()?
                }
            };
            Some(SharedStdParse {
                module,
                prelude_named: if dotted == ["std", "prelude"] {
                    PreludeUse::default()
                } else {
                    PreludeUse::named_in(source, &words)
                },
                words,
                file,
            })
        })
        .as_ref()
}

/// The names of the bodied methods of the `native struct` decls of `module`, sorted and deduped.
fn native_body_names(module: &Module) -> Vec<String> {
    let mut names: Vec<String> = module
        .stmts
        .iter()
        .filter_map(|s| {
            if let StmtKind::NativeStruct { bodied_methods, .. } = &s.kind {
                Some(bodied_methods)
            } else {
                None
            }
        })
        .flatten()
        .map(|m| m.name.clone())
        .collect();
    names.sort();
    names.dedup();
    names
}

/// The bodied methods of the embedded prelude's `native struct` decls (`int.from`, `int.try_from`):
/// a graph whose non-prelude sources name none of them skips their bodies ([`PreludeUse`]). Read
/// from the decls, once per process.
fn prelude_native_body_names() -> &'static [String] {
    static NAMES: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    NAMES.get_or_init(|| {
        std_module_ast("prelude.chz")
            .map(native_body_names)
            .unwrap_or_default()
    })
}

/// The AST of the embedded std file `rel` (`"ops.chz"`), from the shared parse. The spans carry the
/// file's own id. `None` when `rel` is not embedded or does not parse.
pub fn std_module_ast(rel: &str) -> Option<&'static Module> {
    let index = std_embed::STD_FILES.iter().position(|(k, _)| *k == rel)?;
    let dotted: Vec<String> = std::iter::once("std".to_string())
        .chain(rel.trim_end_matches(".chz").split('/').map(str::to_string))
        .collect();
    shared_std_parse_at(index, &dotted).map(|p| &p.module)
}

/// How many times this process lexed and parsed the embedded TEXT of the std file `rel` (0 when its
/// artifact decodes).
#[cfg(test)]
fn std_parse_count(rel: &str) -> u32 {
    let index = std_embed::STD_FILES
        .iter()
        .position(|(k, _)| *k == rel)
        .expect("an embedded std file");
    std_slots()[index]
        .parses
        .load(std::sync::atomic::Ordering::Relaxed)
}

/// A stable, distinct id for a native (virtual) std module — a sentinel path that can never collide
/// with a real file (it is never canonicalized / read).
fn native_id(name: &str) -> ModuleId {
    ModuleId(PathBuf::from(format!("<native:{name}>")))
}

/// The synthetic full-path bind for an un-aliased `import a.b[.c]` (TICKET-175): the same module
/// again under the dotted alias `a.b[.c]`, so `a.b.X` resolves like `b.X`. An alias is an ident in
/// source, so a dotted one can never collide with a user name. `None` for any other import.
fn full_path_import(import: &Import) -> Option<Import> {
    match import {
        Import::Module {
            path,
            alias: None,
            name_span,
        } if path.len() >= 2 => Some(Import::Module {
            path: path.clone(),
            alias: Some(path.join(".")),
            name_span: *name_span,
        }),
        Import::Module { .. } | Import::From { .. } | Import::Variants { .. } => None,
    }
}

/// Is `path` the `std` of `import n1, n2 from std`? That form names modules, so
/// [`expand_std_namespace`] turns each name into a module import.
pub fn is_std_namespace_from(path: &[String]) -> bool {
    path.len() == 1 && path[0] == "std"
}

/// Expand `import n1, n2 as a from std` into one `import std.<n> as <bound>` per name (TICKET-175):
/// `std` is a namespace of modules, so each name is a module, as in Python's `from os import path`.
/// The full path `std.<n>` is NOT bound. An expanded entry that binds its member under its own name
/// is dropped when the same file also holds an un-aliased `import std.<n>`: both spellings name one
/// module and bind one name. At most one entry is dropped per plain import, so a literal duplicate
/// still reaches the checker's `'<n>' is already imported`.
fn expand_std_namespace(imports: Vec<(Import, Span)>) -> Vec<(Import, Span)> {
    let mut plain: HashSet<String> = imports
        .iter()
        .filter_map(|(import, _)| match import {
            Import::Module {
                path, alias: None, ..
            } if path.len() == 2 && path[0] == "std" => Some(path[1].clone()),
            Import::Module { .. } | Import::From { .. } | Import::Variants { .. } => None,
        })
        .collect();
    let mut out = Vec::with_capacity(imports.len());
    for (import, span) in imports {
        match import {
            Import::From {
                path,
                names,
                name_spans,
            } if is_std_namespace_from(&path) => {
                for (i, (member, alias)) in names.into_iter().enumerate() {
                    let bound = alias.unwrap_or_else(|| member.clone());
                    if bound == member && plain.remove(&member) {
                        continue;
                    }
                    out.push((
                        Import::Module {
                            path: vec!["std".to_string(), member],
                            alias: Some(bound),
                            name_span: name_spans.get(i).copied().unwrap_or_default(),
                        },
                        span,
                    ));
                }
            }
            other @ Import::Module { .. }
            | other @ Import::From { .. }
            | other @ Import::Variants { .. } => out.push((other, span)),
        }
    }
    out
}

fn import_path(import: &Import) -> Vec<String> {
    match import {
        Import::Module { path, .. } => path.clone(),
        Import::From { path, .. } => path.clone(),
        // A variant import names an enum of the importing file, never a module.
        Import::Variants { .. } => Vec::new(),
    }
}

fn dotted_label(dotted: &[String]) -> String {
    if dotted.is_empty() {
        "<entry>".to_string()
    } else {
        dotted.join(".")
    }
}

fn opt_label(dotted: &[String]) -> Option<String> {
    if dotted.is_empty() {
        None
    } else {
        Some(dotted.join("."))
    }
}

fn prefix(dotted: &[String], msg: String) -> String {
    if dotted.is_empty() {
        msg
    } else {
        format!("in module '{}': {msg}", dotted.join("."))
    }
}

/// Make a path absolute (without requiring it to exist).
fn abs(p: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|d| d.join(p))
            .unwrap_or_else(|_| p.to_path_buf())
    }
}

/// Canonicalize if the file exists; otherwise fall back to an absolute, lexically-normalized path
/// (so a missing module still gets a stable id for the error path). `pub(crate)`: also used by
/// `editor::diagnostics_inner` to compare a resolve error's self-attributed path against the caller's
/// raw entry path — see that call site for why a raw comparison is unsound.
/// The module key for a path: what [`ModuleId`] holds, and therefore what `path_for`
/// reports for a diagnostic's file. ANY cache keyed by module path must build its key with
/// this, or it silently misses for every non-canonical spelling of the same file — which is
/// how `render_diag`'s pre-seeded entry source came to be re-read from disk (TICKET-007).
pub fn canonical_or_abs(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| normalize(&abs(p)))
}

/// Lexical `.`/`..` normalization (no filesystem access) — a stable key for non-existent files.
fn normalize(p: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other @ Component::Prefix(_)
            | other @ Component::RootDir
            | other @ Component::Normal(_) => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::test_support::TmpDir;

    // 0-std. `std.*` module source comes from the EMBEDDED table (an installed binary has no checkout).
    // NOTE: this must never set/unset `$CHEZZI_STD` — it is process-global and every other test in this
    // parallel harness builds graphs through `std_root()`. The env arm is verified E2E in the shell.
    #[test]
    fn std_source_serves_std_from_embedded() {
        let d = |segs: &[&str]| -> Vec<String> { segs.iter().map(|s| s.to_string()).collect() };

        for segs in [
            &["std", "prelude"][..],
            &["std", "math"][..], // file-backed native module
            &["std", "concurrency", "collection"][..], // nested dir
        ] {
            let src = std_source(&d(segs))
                .unwrap_or_else(|e| panic!("std_source({segs:?}) missed ({e:?}) — not embedded?"));
            assert!(!src.is_empty(), "{segs:?} embedded source is empty");
        }

        // Same bytes as the embedded table (no disk in the no-env path).
        assert_eq!(
            std_source(&d(&["std", "math"])).unwrap(),
            std_embed::lookup("math.chz").unwrap()
        );

        // A std module that does not exist → NoSuchModule (a clean diagnostic, not a disk read).
        assert!(matches!(
            std_source(&d(&["std", "nope"])),
            Err(StdMiss::NoSuchModule)
        ));
        // Non-std paths are never intercepted — they stay project-root disk reads.
        assert!(matches!(
            std_source(&d(&["myapp", "util"])),
            Err(StdMiss::NotStd)
        ));
    }

    // 0-std-override. A FAILED read out of a `$CHEZZI_STD` tree must name that tree + the real IO
    // error — never claim "no such module in the stdlib", which is false (the module IS embedded) and
    // hides the one thing the user can act on: the path they supplied. `std_source` reads the env var,
    // so exercise `std_miss_message` on the constructed miss rather than mutating process-global env
    // (this harness runs in parallel; see the note on `std_source_serves_std_from_embedded`).
    #[test]
    fn override_read_failure_names_the_override_path_not_the_stdlib() {
        let dotted = vec!["std".to_string(), "math".to_string()];
        let miss = StdMiss::OverrideRead {
            path: PathBuf::from("/typo/std/math.chz"),
            err: std::io::Error::new(std::io::ErrorKind::PermissionDenied, "permission denied"),
        };
        let msg = std_miss_message(&dotted, &miss);
        assert!(msg.contains("/typo/std/math.chz"), "msg: {msg}");
        assert!(msg.contains("CHEZZI_STD"), "msg: {msg}");
        assert!(msg.contains("permission denied"), "msg: {msg}");
        assert!(
            !msg.contains("no such module"),
            "a failed override read must not assert the module is absent: {msg}"
        );
    }

    // 0-std-err. A missing `std.*` module must NOT leak the BUILD MACHINE's checkout path — on an
    // installed binary that path is meaningless (and may not exist).
    #[test]
    fn missing_std_module_error_does_not_leak_build_path() {
        let d = TmpDir::new();
        let entry = d.write("main.chz", "import std.nope\n");
        let err = build_graph(&entry).expect_err("import std.nope must fail");
        assert!(err.message.contains("std.nope"), "msg: {}", err.message);
        assert!(err.message.contains("stdlib"), "msg: {}", err.message);
        assert!(
            !err.message
                .contains(&*crate::native::std_embed::checkout_root().to_string_lossy()),
            "the diagnostic leaks the build-time checkout path: {}",
            err.message
        );
    }

    // 0a. The entry-source override is used verbatim instead of reading the entry from disk.
    #[test]
    fn entry_source_override_used() {
        // A path that does not exist on disk: only the override lets this resolve.
        let graph = build_graph_with_entry_source(
            Path::new("/nonexistent/chezzi_editor/x.chz"),
            Some("x = 1\n".into()),
        )
        .expect("override source should resolve without a disk read");
        // The entry module's AST came from the override (one assignment statement).
        let entry = graph.modules.last().unwrap();
        assert_eq!(entry.id, graph.entry);
        assert_eq!(entry.ast.stmts.len(), 1);
    }

    // 0a2. The in-memory entry wins over disk even when a root is also pinned — the shape bare
    // `chezzi run` needs: read once, then thread the source AND the root together.
    #[test]
    fn entry_source_and_root_prefers_the_in_memory_entry() {
        let d = TmpDir::new();
        d.write("chezzi.toml", "[project]\nentrypoint = \"main\"\n");
        let entry = d.write("main.chz", "(((\n");
        let root = d.join("");
        let graph =
            build_graph_with_entry_source_and_root(&entry, Some("x := 1\n".into()), Some(root))
                .expect("in-memory entry should resolve despite unparseable bytes on disk");
        let entry_mod = graph.modules.last().unwrap();
        assert_eq!(entry_mod.id, graph.entry);
        assert_eq!(entry_mod.ast.stmts.len(), 1);
    }

    // 0b. With `None`, behavior is identical to build_graph (reads the entry from disk).
    #[test]
    fn override_none_equals_disk() {
        let t = TmpDir::new();
        let entry = t.write("main.chz", "y = 2\nz = y + 1\n");
        let a = build_graph(&entry).expect("disk build");
        let b = build_graph_with_entry_source(&entry, None).expect("delegated build");
        assert_eq!(a.entry, b.entry);
        assert_eq!(a.modules.len(), b.modules.len());
        assert_eq!(
            a.modules.last().unwrap().ast.stmts.len(),
            b.modules.last().unwrap().ast.stmts.len()
        );
    }

    // 0c. std.prelude (phase 3a) is ALWAYS-LINKED into every graph, and the entry still lands LAST
    // (the always-linked module is import-free, so it precedes the entry DFS).
    #[test]
    fn prelude_always_linked_and_entry_last() {
        let t = TmpDir::new();
        let entry = t.write("main.chz", "x = 1\n");
        let graph = build_graph(&entry).expect("build");
        assert!(
            graph.modules.iter().any(|m| m.dotted == ["std", "prelude"]),
            "std.prelude must be always-linked into the graph"
        );
        // The entry is still the final module.
        assert_eq!(graph.modules.last().unwrap().id, graph.entry);
        // Dedup: a second build doesn't double-count the prelude.
        let prelude_count = graph
            .modules
            .iter()
            .filter(|m| m.dotted == ["std", "prelude"])
            .count();
        assert_eq!(prelude_count, 1, "std.prelude must appear exactly once");
    }

    // 0d. When the ENTRY file IS the always-injected prelude stub, the always-injected `b.visit(...)`
    // runs first and the entry's own visit is deduped by `visited` → without the resolver entry-last
    // backstop the graph could end with `modules.last() != graph.entry`. The backstop moves the entry
    // module to the tail so the positional-entry contract holds even here.
    #[test]
    fn entry_is_prelude_stub_still_designated_last() {
        // entry == std/prelude.chz: prelude is visited FIRST (and deduped when the entry re-visits it).
        let entry = std_root().join("prelude.chz");
        let graph = build_graph(&entry).expect("build (prelude entry)");
        assert_eq!(
            graph.modules.last().unwrap().id,
            graph.entry,
            "entry (std.prelude) must be the final module even when injected first"
        );
        assert_eq!(
            graph
                .modules
                .iter()
                .filter(|m| m.dotted == ["std", "prelude"])
                .count(),
            1,
            "std.prelude must appear exactly once"
        );
    }

    // 1. find_root walks up to the chezzi.toml marker.
    #[test]
    fn find_root_uses_chezzi_toml() {
        let t = TmpDir::new();
        t.write("chezzi.toml", "");
        let entry = t.write("sub/deep/main.chz", "fn main(): print(1)\n");
        let root = find_root(&entry);
        assert_eq!(canonical_or_abs(&root), canonical_or_abs(&t.0));
    }

    // 2. No marker anywhere → root is the entry's own dir (no run-relative footgun).
    #[test]
    fn find_root_falls_back_to_entry_dir() {
        let t = TmpDir::new();
        let entry = t.write("sub/main.chz", "fn main(): print(1)\n");
        let root = find_root(&entry);
        assert_eq!(canonical_or_abs(&root), canonical_or_abs(&t.join("sub")));
    }

    // 3. Local dotted path → <root>/a/b/c.chz.
    #[test]
    fn resolve_local_dotted_path() {
        let root = PathBuf::from("/proj");
        let std = PathBuf::from("/proj/std");
        let got = module_file(&["a".into(), "b".into(), "c".into()], &root, &std);
        assert_eq!(got, PathBuf::from("/proj/a/b/c.chz"));
    }

    // 4. std.* resolves under the std dir (path only — std/ ships no content in M4.5).
    #[test]
    fn resolve_std_path_points_at_std_dir() {
        let root = PathBuf::from("/proj");
        let std = PathBuf::from("/somewhere/std");
        let got = module_file(&["std".into(), "io".into()], &root, &std);
        assert_eq!(got, PathBuf::from("/somewhere/std/io.chz"));
    }

    // 5. A direct cycle is a clean error, not a stack overflow.
    #[test]
    fn cycle_detected_cleanly() {
        let t = TmpDir::new();
        let entry = t.write("a.chz", "import b\nfn main(): print(1)\n");
        t.write("b.chz", "import a\nfn f(): print(2)\n");
        let err = build_graph(&entry).unwrap_err();
        assert!(err.message.contains("cycle"), "got: {}", err.message);
        assert!(
            err.message.contains("a") && err.message.contains("b"),
            "got: {}",
            err.message
        );
    }

    // 6. A missing imported module is a clean error, not a panic.
    #[test]
    fn missing_module_is_clean_error() {
        let t = TmpDir::new();
        let entry = t.write("main.chz", "import nope.thing\nfn main(): print(1)\n");
        let err = build_graph(&entry).unwrap_err();
        assert!(
            err.message.contains("cannot find module"),
            "got: {}",
            err.message
        );
        assert!(err.message.contains("nope.thing"), "got: {}", err.message);
        // Entry-level import: no "in module" prefix (matches how type errors at entry level carry
        // no module attribution). Guards against over-prefixing once Bug-1 wraps with prefix().
        assert!(
            !err.message.contains("in module"),
            "entry-level import must not be module-prefixed, got: {}",
            err.message
        );
    }

    // 6b. A missing module imported from a NON-entry module names the importing module, so a
    // user invoking the entry can tell which file `line N` is in. (Bug 1.)
    #[test]
    fn missing_module_in_imported_module_names_importer() {
        let t = TmpDir::new();
        let main = t.write("main.chz", "import deep\nfn main(): print(1)\n");
        t.write(
            "deep.chz",
            "# pad\n# pad\n# pad\nimport ghost from doesnotexist\nfn f(): print(1)\n",
        );
        let err = build_graph(&main).unwrap_err();
        assert!(
            err.message.contains("in module 'deep'"),
            "got: {}",
            err.message
        );
        assert!(
            err.message.contains("cannot find module 'doesnotexist'"),
            "got: {}",
            err.message
        );
        assert_eq!(err.span.line, 4, "span should point at the bad import line");
    }

    // 6c. A bare `import std` inside a NON-entry module likewise names the importing module. (Bug 1.)
    #[test]
    fn bare_std_in_imported_module_names_importer() {
        let t = TmpDir::new();
        let main = t.write("main.chz", "import deep\nfn main(): print(1)\n");
        t.write("deep.chz", "import std\nfn f(): print(1)\n");
        let err = build_graph(&main).unwrap_err();
        assert!(
            err.message.contains("reserved namespace"),
            "got: {}",
            err.message
        );
        assert!(
            err.message.contains("in module 'deep'"),
            "got: {}",
            err.message
        );
    }

    // 7. A bare `import std` is a clear reserved-namespace diagnostic, NOT a confusing internal
    // install-path leak. A project-local `std.chz` next to main is intentionally ignored.
    #[test]
    fn bare_std_import_is_reserved_namespace() {
        let t = TmpDir::new();
        t.write("chezzi.toml", "");
        t.write("std.chz", "x = 1\n");
        let entry = t.write("main.chz", "import std\nfn main(): print(1)\n");
        let err = build_graph(&entry).unwrap_err();
        assert!(
            err.message.contains("reserved namespace"),
            "got: {}",
            err.message
        );
        // Must not leak the internal install path (`<crate>/std.chz`).
        assert!(!err.message.contains(".chz"), "got: {}", err.message);
    }

    // TICKET-175: `import std` stays a reserved namespace, so `std.math.X` after it is not a full
    // path, and the error names the fix (`import std.math`).
    #[test]
    fn bare_std_import_keeps_full_paths_unavailable() {
        let t = TmpDir::new();
        let entry = t.write("main.chz", "import std\nprint(std.math.sqrt(9.0))\n");
        let err = build_graph(&entry).unwrap_err();
        assert!(
            err.message.contains("reserved namespace") && err.message.contains("e.g. 'std.math'"),
            "got: {}",
            err.message
        );
    }

    // 8. std.concurrency (phase 4c-concurrency) is FILE-BACKED: it keeps the `native` marker (runtime
    // dispatch stays name-keyed / opcode-backed) but the resolver loads the REAL `std/concurrency.chz`
    // AST — its three `native struct` decls (Shared/RwShared/Atomic, WITH harvested method
    // tables) are present, unlike a virtual native module's empty AST. This was the LAST virtual native
    // std module; after its migration EVERY native std module is file-backed.
    #[test]
    fn native_std_module_is_file_backed() {
        let t = TmpDir::new();
        let entry = t.write("main.chz", "import std.concurrency\nfn main(): print(1)\n");
        let graph = build_graph(&entry).unwrap();
        let m = graph
            .modules
            .iter()
            .find(|m| m.label() == "std.concurrency")
            .expect("std.concurrency should be in the graph");
        // The native marker is KEPT (runtime member dispatch stays name-keyed / opcode-backed), but the
        // AST is the REAL file (non-empty), unlike the old virtual std.concurrency.
        assert_eq!(m.native, Some("std.concurrency"));
        assert!(
            !m.ast.stmts.is_empty(),
            "std.concurrency must load the real std/concurrency.chz AST (native structs)"
        );
        assert!(
            m.ast.stmts.iter().any(|s| matches!(
                &s.kind,
                crate::ast::StmtKind::NativeStruct { name, .. } if name == "Shared"
            )),
            "std.concurrency AST must carry `native struct Shared`"
        );
        // Dependencies precede dependents: the native module loads before the entry.
        assert_eq!(graph.modules.last().unwrap().id, graph.entry);
    }

    // 8a. Every native module (`native::MODULES`) keeps the `native` marker (its member values come
    // from the native registry) and loads its REAL `std/<M>.chz` AST, whose bodyless `native fn`
    // decls the checker harvests as the sig source.
    #[test]
    fn every_native_module_loads_its_file() {
        for (name, _) in crate::native::MODULES {
            let t = TmpDir::new();
            let entry = t.write("main.chz", &format!("import {name}\nfn main(): print(1)\n"));
            let graph = build_graph(&entry).unwrap();
            let m = graph
                .modules
                .iter()
                .find(|m| m.label() == *name)
                .unwrap_or_else(|| panic!("{name} should be in the graph"));
            assert_eq!(m.native, Some(*name));
            assert!(
                m.ast.stmts.iter().any(|s| matches!(
                    &s.kind,
                    crate::ast::StmtKind::Native(_) | crate::ast::StmtKind::NativeStruct { .. }
                )),
                "{name} must load its real std file (a `native fn` or `native struct` decl)"
            );
        }
    }

    #[test]
    fn math_loads_its_file_with_native_marker() {
        let t = TmpDir::new();
        let entry = t.write("main.chz", "import std.math\nfn main(): print(1)\n");
        let graph = build_graph(&entry).unwrap();
        let m = graph
            .modules
            .iter()
            .find(|m| m.label() == "std.math")
            .expect("std.math should be in the graph");
        assert_eq!(m.native, Some("std.math"));
        assert!(
            m.ast
                .stmts
                .iter()
                .any(|s| matches!(&s.kind, crate::ast::StmtKind::Native(d) if d.name == "sqrt")),
            "std.math must load the real std/math.chz AST (native fn sqrt)"
        );
        assert_eq!(graph.modules.last().unwrap().id, graph.entry);
    }

    // 8b. std.regex keeps the `native` marker (its member values come from `native_members`) and
    // the resolver loads the REAL `std/regex.chz` AST — the
    // `native struct Match` + `native fn` decls are present (the checker harvests them as the sig
    // source, retiring the companion stub + the native_module_sig regex arm). Entry-last invariant holds.
    #[test]
    fn std_regex_is_file_backed_with_native_marker() {
        let t = TmpDir::new();
        let entry = t.write("main.chz", "import std.regex\nfn main(): print(1)\n");
        let graph = build_graph(&entry).unwrap();
        let m = graph
            .modules
            .iter()
            .find(|m| m.label() == "std.regex")
            .expect("std.regex should be in the graph");
        // The native marker is KEPT (unlike a normal user module) so runtime member dispatch stays
        // name-keyed, and the AST is the REAL file (non-empty).
        assert_eq!(m.native, Some("std.regex"));
        assert!(
            !m.ast.stmts.is_empty(),
            "std.regex must load the real std/regex.chz AST (native struct + native fns)"
        );
        assert!(
            m.ast.stmts.iter().any(|s| matches!(
                &s.kind,
                crate::ast::StmtKind::NativeStruct { name, .. } if name == "Match"
            )),
            "std.regex AST must carry `native struct Match`"
        );
        assert!(
            m.ast
                .stmts
                .iter()
                .any(|s| matches!(&s.kind, crate::ast::StmtKind::Native(d) if d.name == "find")),
            "std.regex AST must carry the `native fn find` decl"
        );
        // Entry-last invariant holds.
        assert_eq!(graph.modules.last().unwrap().id, graph.entry);
    }

    // Phase 4e — std.encoding/crypto/uuid/time are FILE-BACKED like std.regex: the resolver KEEPS the
    // `native` marker (runtime dispatch stays name-keyed via `native_members`) but loads the REAL
    // `std/<M>.chz` AST, whose bodyless `native fn` decls are the checker's sig source.
    #[test]
    fn enc_crypto_uuid_time_are_file_backed_with_native_marker() {
        for (imp, label, a_fn) in [
            ("std.encoding", "std.encoding", "base64_encode"),
            ("std.crypto", "std.crypto", "sha256"),
            ("std.uuid", "std.uuid", "v4"),
            ("std.time", "std.time", "now"),
        ] {
            let t = TmpDir::new();
            let entry = t.write("main.chz", &format!("import {imp}\nfn main(): print(1)\n"));
            let graph = build_graph(&entry).unwrap();
            let m = graph
                .modules
                .iter()
                .find(|m| m.label() == label)
                .unwrap_or_else(|| panic!("{label} should be in the graph"));
            assert_eq!(m.native, Some(label));
            assert!(
                !m.ast.stmts.is_empty(),
                "{label} must load the real std/*.chz AST (native fns)"
            );
            assert!(
                m.ast
                    .stmts
                    .iter()
                    .any(|s| matches!(&s.kind, crate::ast::StmtKind::Native(d) if d.name == a_fn)),
                "{label} AST must carry the `native fn {a_fn}` decl"
            );
        }
    }

    // 9. find_root_from_dir starts AT the given dir (cwd) and walks up to the chezzi.toml marker.
    #[test]
    fn find_root_from_dir_walks_up() {
        let t = TmpDir::new();
        t.write("chezzi.toml", "");
        let nested = t.join("sub/deep");
        std::fs::create_dir_all(&nested).unwrap();
        // From a nested dir we find the root.
        let root = find_root_from_dir(&nested).expect("should find root");
        assert_eq!(canonical_or_abs(&root), canonical_or_abs(&t.0));
        // From the root dir itself (the cwd case) we find it without going up.
        let root2 = find_root_from_dir(&t.0).expect("should find root at start dir");
        assert_eq!(canonical_or_abs(&root2), canonical_or_abs(&t.0));
    }

    // 10. No marker anywhere → None (so the caller can emit a clear "no chezzi.toml" error).
    #[test]
    fn find_root_from_dir_none_without_marker() {
        let t = TmpDir::new();
        let nested = t.join("a/b");
        std::fs::create_dir_all(&nested).unwrap();
        assert!(
            find_root_from_dir(&nested).is_none(),
            "no marker → None, got Some"
        );
    }

    // 11. The user's verification concern: entrypoint imports resolve ROOT-relative, not
    //     file-relative. A project root with chezzi.toml + entrypoint = "src.main"; src/main.chz
    //     imports `lib` (at root) AND `src.utils.common`. All four modules must resolve.
    #[test]
    fn entrypoint_imports_are_root_relative() {
        let t = TmpDir::new();
        t.write("chezzi.toml", "[project]\nentrypoint = \"src.main\"\n");
        t.write("lib.chz", "fn helper(): print(1)\n");
        t.write(
            "src/main.chz",
            "import lib\nimport src.utils.common\nfn main(): print(1)\n",
        );
        t.write("src/utils/common.chz", "fn shared(): print(1)\n");

        // Resolve the entrypoint exactly like bare `chezzi run` will: dotted "src.main" → file.
        let root = t.0.clone();
        let entry = module_file(&["src".into(), "main".into()], &root, &std_root());
        assert_eq!(
            canonical_or_abs(&entry),
            canonical_or_abs(&t.join("src/main.chz"))
        );

        let graph = build_graph(&entry).unwrap();
        let labels: Vec<String> = graph.modules.iter().map(|m| m.label()).collect();
        // `import lib` resolves to <root>/lib.chz (root-relative, NOT src/lib.chz).
        let lib = graph
            .modules
            .iter()
            .find(|m| m.label() == "lib")
            .expect("lib must resolve");
        assert_eq!(
            canonical_or_abs(&lib.id.0),
            canonical_or_abs(&t.join("lib.chz")),
            "import lib must be root-relative; labels: {labels:?}"
        );
        // `import src.utils.common` resolves to <root>/src/utils/common.chz.
        let common = graph
            .modules
            .iter()
            .find(|m| m.label() == "src.utils.common")
            .expect("src.utils.common must resolve");
        assert_eq!(
            canonical_or_abs(&common.id.0),
            canonical_or_abs(&t.join("src/utils/common.chz")),
            "import src.utils.common must be root-relative; labels: {labels:?}"
        );
        assert!(labels.contains(&"lib".to_string()));
        assert!(labels.contains(&"src.utils.common".to_string()));
        assert_eq!(graph.modules.last().unwrap().id, graph.entry);
    }

    // 7. A diamond loads the shared module once; deps precede dependents, entry last.
    #[test]
    fn diamond_loads_each_module_once() {
        let t = TmpDir::new();
        let entry = t.write("main.chz", "import a\nimport b\nfn main(): print(1)\n");
        t.write("a.chz", "import c\nfn fa(): print(1)\n");
        t.write("b.chz", "import c\nfn fb(): print(1)\n");
        t.write("c.chz", "fn fc(): print(1)\n");
        let graph = build_graph(&entry).unwrap();

        let labels: Vec<String> = graph.modules.iter().map(|m| m.label()).collect();
        assert_eq!(
            labels.iter().filter(|l| *l == "c").count(),
            1,
            "c loaded more than once: {labels:?}"
        );

        let pos = |name: &str| labels.iter().position(|l| l == name).unwrap();
        assert!(
            pos("c") < pos("a") && pos("c") < pos("b"),
            "deps before dependents: {labels:?}"
        );
        // Entry is last and has no dotted name.
        assert_eq!(graph.modules.last().unwrap().id, graph.entry);
    }

    // 12. A pathological acyclic-but-very-deep import chain is a clean diagnostic, not a host
    //     stack-overflow / SIGABRT. Tested at an injected tiny `max_depth` (8) over a short on-disk
    //     chain so the guard fires with trivial recursion — the real 2000 constant can only be
    //     exercised on the 8MB main thread (the test-harness worker stack is far smaller).
    fn deep_chain_builder(root: PathBuf, max_depth: usize) -> Builder {
        Builder {
            project_root: root,
            std_root: std_root(),
            visited: HashMap::new(),
            on_stack: Vec::new(),
            order: Vec::new(),
            entry_override: None,
            max_depth,
            file_seq: std::cell::Cell::new(STD_FILE_IDS),
            prelude_named: std::cell::Cell::new(PreludeUse::default()),
            words: std::cell::RefCell::new(HashMap::new()),
        }
    }

    #[test]
    fn deep_chain_guarded_not_crash() {
        let t = TmpDir::new();
        // Linear chain m0 -> m1 -> ... -> m11 (12 modules deep, safe to recurse on any thread).
        for k in 0..11 {
            t.write(
                &format!("m{k}.chz"),
                &format!("import m{}\nfn f(): print(1)\n", k + 1),
            );
        }
        let entry = t.write("m11.chz", "fn f(): print(1)\n");
        let entry_id = ModuleId(canonical_or_abs(&t.join("m0.chz")));
        let mut b = deep_chain_builder(t.0.clone(), 8);
        let err = b
            .visit(&entry_id, &[], Span::RUNTIME)
            .expect_err("a 12-deep chain must trip the depth-8 guard");
        assert!(
            err.message.contains("import chain too deep"),
            "got: {}",
            err.message
        );
        let _ = entry; // keep the temp file alive until here
    }

    // 12b. The depth-guard diagnostic is attributed to the offending import inside the importing
    //      module (non-{1,1} span + "in module" prefix), matching cycle/missing-module attribution.
    #[test]
    fn deep_chain_error_attributes_importer() {
        let t = TmpDir::new();
        for k in 0..11 {
            t.write(
                &format!("m{k}.chz"),
                &format!("import m{}\nfn f(): print(1)\n", k + 1),
            );
        }
        t.write("m11.chz", "fn f(): print(1)\n");
        let entry_id = ModuleId(canonical_or_abs(&t.join("m0.chz")));
        let mut b = deep_chain_builder(t.0.clone(), 8);
        let err = b.visit(&entry_id, &[], Span::RUNTIME).unwrap_err();
        // The offending import lives inside a non-entry module, so it carries a module prefix and
        // the span of the `import` statement (line 1 of that module), never the entry's synthetic {1,1}.
        assert!(
            err.message.contains("in module"),
            "depth error must name the importing module, got: {}",
            err.message
        );
        assert_eq!(
            err.span.line, 1,
            "span should be the failing import statement"
        );
        assert!(
            err.module.is_some(),
            "depth error should carry the target dotted label"
        );
    }

    // TICKET-265 — a std module is decoded once per process and every graph shares the
    // result, so its `Span::file` id cannot depend on the graph: two graphs that load `std.cmp`
    // in a different order give it the same id and the same AST.
    #[test]
    fn a_std_module_has_one_file_id_and_one_ast_across_graphs() {
        let t = TmpDir::new();
        let first = t.write(
            "first.chz",
            "import Eq from std.cmp\nfn f[T: Eq](a: T) -> T:\n    return a\n",
        );
        let second = t.write(
            "second.chz",
            "import std.string\nimport std.cmp\nimport Eq from std.cmp\nfn g[T: Eq](a: T) -> T:\n    return a\n",
        );
        let cmp_of = |entry: &Path| {
            let g = build_graph(entry).expect("graph should build");
            g.modules
                .into_iter()
                .find(|m| m.dotted == ["std", "cmp"])
                .expect("std.cmp is in the graph")
        };
        let (a, b) = (cmp_of(&first), cmp_of(&second));
        assert_eq!(a.file, b.file, "std.cmp changed file id between graphs");
        assert_eq!(
            format!("{:?}", a.ast),
            format!("{:?}", b.ast),
            "std.cmp parsed to different ASTs"
        );
        assert_eq!(
            std_parse_count("cmp.chz"),
            0,
            "std.cmp was lexed and parsed at run time"
        );
    }

    // TICKET-282 — a std import costs about 3.4 ms because every run lexes and parses the embedded
    // std source again. The AST comes from a build-time artifact, so a run lexes and parses no std
    // file. The test inverts the `== 1` pin in the test above.
    #[test]
    fn a_std_import_lexes_and_parses_no_std_source_at_run_time() {
        let t = TmpDir::new();
        let entry = t.write(
            "main.chz",
            "import Eq from std.cmp\nfn f[T: Eq](a: T) -> T:\n    return a\n",
        );
        build_graph(&entry).expect("graph should build");
        assert_eq!(
            std_parse_count("cmp.chz"),
            0,
            "std.cmp was lexed and parsed at run time"
        );
    }

    // W7-49 — `Span::file` is a TABLE KEY component, so the ONE thing that can make the fix silently
    // not work is a lex seam that forgets to stamp it, leaving two modules both on `file: 0`. Assert
    // the property as a GRAPH-LEVEL invariant over every module (not a spot check): every id is
    // non-zero and pairwise distinct, and every span a module's own source lexed to carries that
    // module's id. A new resolver lex path that skips the stamp fails this.
    #[test]
    fn every_module_gets_a_distinct_nonzero_span_file_id() {
        let t = TmpDir::new();
        t.write("chezzi.toml", "[project]\nname = \"g\"\n");
        t.write("a.chz", "fn fa() -> int:\n    return 1\n");
        t.write(
            "b.chz",
            "import a\nfn fb() -> int:\n    return a.fa() + 1\n",
        );
        let entry = t.write(
            "main.chz",
            "import a\nimport b\nfn main():\n    print(b.fb())\n",
        );

        let g = build_graph(&entry).expect("graph should build");
        assert!(
            g.modules.len() >= 3,
            "expected at least the 3 written modules, got {}",
            g.modules.len()
        );

        let mut seen: HashMap<u32, String> = HashMap::new();
        for lm in &g.modules {
            assert_ne!(
                lm.file,
                0,
                "module {} got the synthesized/standalone sentinel id 0",
                lm.label()
            );
            if let Some(other) = seen.insert(lm.file, lm.label()) {
                panic!(
                    "modules {} and {} share span file id {} — the side-table keys alias",
                    other,
                    lm.label(),
                    lm.file
                );
            }
            // Every span this module's own source lexed to carries this module's id.
            for stmt in &lm.ast.stmts {
                if stmt.span.line == 0 {
                    continue; // synthesized
                }
                assert_eq!(
                    stmt.span.file,
                    lm.file,
                    "a stmt span in {} carries file {} (module id is {})",
                    lm.label(),
                    stmt.span.file,
                    lm.file
                );
            }
        }
    }

    // A `from` member holds a slot exactly when its home module lists it: a type holds none.
    #[test]
    fn a_type_only_from_import_holds_no_slot() {
        let t = TmpDir::new();
        let main = t.write(
            "main.chz",
            "import v, f, abs, S, E, Pr, Count, Deep, deepf from lib2\nimport exit from std.os\nimport Match from std.regex\nimport pi from std.math\nprint(1)\n",
        );
        t.write(
            "lib2.chz",
            "import Deep, deepf from lib3\nv := 1\nfn f() -> int:\n    return 1\nextern \"libc.so.6\":\n    fn abs(x: int) -> int\nstruct S:\n    a: int\nenum E:\n    A\nprotocol Pr:\n    fn p(self) -> int\ntype Count = int\n",
        );
        t.write(
            "lib3.chz",
            "type Deep = int\nfn deepf() -> int:\n    return 1\n",
        );
        let graph = build_graph(&main).expect("build");
        let binds = graph_global_binds(&graph);
        let entry = graph
            .modules
            .iter()
            .position(|m| m.id == graph.entry)
            .expect("entry");
        let names: Vec<&str> = binds[entry].iter().map(|(n, _)| n.as_str()).collect();
        for held in ["v", "f", "abs", "deepf", "exit", "pi"] {
            assert!(names.contains(&held), "{held} holds a slot: {names:?}");
        }
        for typed in ["S", "E", "Pr", "Count", "Deep", "Match"] {
            assert!(!names.contains(&typed), "{typed} holds no slot: {names:?}");
        }
    }
}
