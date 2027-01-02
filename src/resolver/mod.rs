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
//!   3. `a.b.c` → `<root>/a/b/c.chz`, or the front file `<root>/a/b/c/mod.chz` of the directory
//!      (`paths`). Both files are an error.
//!   4. `.a.b` → `a.b` from the directory of the importing file. `Builder::parse` writes the full path
//!      into the AST, so every later reader sees a path from the root. No `..`.
//!   5. Import cycles are a clean error (Go-style), not lazy resolution.

use crate::ast::{Import, Module, Span, StmtKind};
use crate::base::module_id::{ModuleId, ResolvedImport};
use crate::native::std_embed;
use crate::{lexer, parser};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

mod bundle;
pub use bundle::{Bundle, Sources};

pub mod packages;
pub use packages::{Package, PackageSet};

mod paths;
pub use paths::{is_for_importers, module_below, module_file, passed_on, path_for};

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
mod expander;
pub use expander::build_graph_with_expander;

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
    /// keys injective across the graph (W7-49). Kept here so a diagnostic can map a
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
    /// types (`Ref`, `Iterator`, the FFI widths, `Match`) are RESERVED/NATIVE: they are NOT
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

/// The prelude enum `Channel.try_send` answers with on a full or a closed channel; the VM builds it.
pub const TRY_SEND_ERROR_ENUM: &str = "TrySendError";

/// One struct or enum of `std.prelude` that every module sees with no `import` line.
pub struct PreludeType {
    pub name: &'static str,
    /// TICKET-255 — the words whose presence in a non-prelude source marks the graph as able to
    /// build this struct ([`PreludeUse::named_in`]).
    pub words: &'static [&'static str],
}

/// The structs and enums of `std.prelude` that every module sees with no `import` line: the one list the
/// resolver's implicit import ([`prelude_import`]) and the
/// TICKET-255 method gate ([`PreludeUse`]) read. `RecvError` is built by `Channel.recv`, so a
/// `recv` in the source (a call or a `wait` recv arm) uses it. `Location` is built by `origin()`.
pub const PRELUDE_TYPES: [PreludeType; 4] = [
    PreludeType {
        name: RANGE_STRUCT,
        words: &[RANGE_STRUCT],
    },
    PreludeType {
        name: RECV_ERROR_STRUCT,
        words: &[RECV_ERROR_STRUCT, "recv"],
    },
    PreludeType {
        name: LOCATION_STRUCT,
        words: &[LOCATION_STRUCT],
    },
    PreludeType {
        name: TRY_SEND_ERROR_ENUM,
        words: &[TRY_SEND_ERROR_ENUM, "try_send"],
    },
];

/// TICKET-255 — which [`PRELUDE_TYPES`] a graph can build, by position in that list, and whether
/// it names a bodied method of a prelude `native struct` or `native enum` (`int.from`,
/// `Option.unwrap`). The checker and the compiler skip the method bodies of every prelude type the
/// graph does not use, and the bodied native methods when it names none of them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PreludeUse([bool; PRELUDE_TYPES.len()], bool);

impl PreludeUse {
    /// Every prelude type used: the test graph ([`standalone_graph`]) and a run of the prelude itself.
    pub const ALL: Self = Self([true; PRELUDE_TYPES.len()], true);

    /// The prelude types whose [`PreludeType::words`] `source` holds, and whether its tokens
    /// read a bodied prelude native method ([`prelude_native_body_names`]) as a member
    /// (`words.members`): such a method is reached only through a member path (`int.from(x)`,
    /// `T.from(x)`, `?.from`), and `from` alone is the import keyword.
    fn named_in(source: &str, words: &Words) -> Self {
        Self(
            PRELUDE_TYPES.map(|p| p.words.iter().any(|w| source.contains(w))),
            words.members.iter().any(|w| {
                reached_by(w).any(|n| {
                    let names = prelude_native_body_names();
                    names.binary_search_by(|b| b.as_str().cmp(n)).is_ok()
                })
            }),
        )
    }

    /// True when the graph names a bodied method of a prelude `native struct` or `native enum`.
    pub fn uses_native_bodies(&self) -> bool {
        self.1
    }

    /// Record a use of prelude type `name`.
    pub fn mark(&mut self, name: &str) {
        for (used, p) in self.0.iter_mut().zip(&PRELUDE_TYPES) {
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

    /// True when prelude type `name` is used.
    pub fn uses(&self, name: &str) -> bool {
        self.0
            .iter()
            .zip(&PRELUDE_TYPES)
            .any(|(used, p)| *used && p.name == name)
    }

    /// The names of the prelude types not used.
    pub fn unused(&self) -> Vec<&'static str> {
        self.0
            .iter()
            .zip(&PRELUDE_TYPES)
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
    /// TICKET-255 — the one answer to "can this graph build prelude type X" for each of
    /// [`PRELUDE_TYPES`]. X is used when a module other than the prelude holds one of its words in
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
    /// The identifier words of each module's source, keyed by file id: [`unreached_std_fns`] reads
    /// them again when a macro's output names a skipped fn ([`ModuleGraph::note_words`]).
    pub(crate) words: HashMap<u32, Words>,
    /// The packages of the program: a message reads them to spell an import path ([`path_for`]).
    pub packages: PackageSet,
    /// The text of each user module, and the links that led to them.
    pub sources: Sources,
}

/// TICKET-265 — the top-level fns, or the bodied native methods, of one std module that the program
/// does not reach. The one owner of the test "desugar, the checker and the compiler skip this body":
/// [`SkippedFns::skips`]. A reader takes its module's set from [`ModuleGraph::fn_skips`] or
/// [`ModuleGraph::native_body_skips`].
#[derive(Debug, Clone, Default)]
pub struct SkippedFns(HashSet<String>);

impl SkippedFns {
    /// True when the body of fn `name` is skipped.
    pub fn skips(&self, name: &str) -> bool {
        self.0.contains(name)
    }
}

/// TICKET-265 — the std module whose `parse` fn `json.decode[T]` calls by name.
pub const JSON_MODULE: &[&str] = &["std", "json"];
/// TICKET-265 — the fn of [`JSON_MODULE`] that the compiler calls for `json.decode[T]`. The program
/// never spells it, so the reach set roots it.
pub const JSON_DECODE_PARSE: &str = "parse";
/// The std module that declares `Schema`, whose types `json.decode[T]` reads with their own `read`.
pub const CODEC_MODULE: &[&str] = &["std", "codec"];
/// The fn of [`CODEC_MODULE`] that the compiler calls to give a `Schema` type's `read` its decoder;
/// rooted as [`JSON_DECODE_PARSE`] is.
pub const CODEC_JSON_DECODER: &str = "json_decoder";

/// The runtime key of the prelude type `name` (one of [`PRELUDE_TYPES`]): the type of that name
/// graph module 0 declares. Module 0 is the prelude (the resolver visits it first), and a std type
/// keeps its bare name. The test-only standalone graph has one module, which carries the prelude's
/// declaration.
pub fn prelude_type_key(graph: &ModuleGraph, name: &str) -> String {
    user_type_keys(graph)
        .into_iter()
        .find(|k| k.module == 0 && k.name == name)
        .map_or_else(|| name.to_string(), |k| k.key)
}

impl ModuleGraph {
    /// TICKET-255 — the prelude types whose method bodies the checker skips in `lm`: the unused
    /// ones when `lm` is the prelude, else none (the struct, fields and signatures stay).
    pub fn skipped_prelude_types(&self, lm: &LoadedModule) -> Vec<&'static str> {
        if lm.dotted == ["std", "prelude"] {
            self.prelude_used.unused()
        } else {
            Vec::new()
        }
    }

    /// The bodied native methods (`Option.unwrap`, `str.title`) whose bodies desugar, the checker and
    /// the compiler skip in `lm`. Empty for every module but the prelude, and for the prelude as the
    /// entry (`chezzi check std/prelude.chz` reads every body). Else all of them when no
    /// other module names one ([`PreludeUse::uses_native_bodies`]), else the ones that no other module
    /// spells as a member and no kept prelude body calls. A graph built without source text
    /// (`spelled_members` is `None`) keeps every body.
    pub fn native_body_skips(&self, lm: &LoadedModule) -> SkippedFns {
        if lm.dotted != ["std", "prelude"] || lm.id == self.entry {
            return SkippedFns::default();
        }
        let mut skipped: HashSet<String> = native_body_names(&lm.ast).into_iter().collect();
        if !self.prelude_used.uses_native_bodies() {
            return SkippedFns(skipped);
        }
        let Some(own) = self.words.get(&lm.file) else {
            return SkippedFns::default();
        };
        // The members each bodied method spells: a word belongs to the bodied method that starts last
        // at or before its line. Overloads across types (`int.from`, `float.from`) share one name.
        let mut starts: Vec<(u32, &str)> = native_bodies(&lm.ast)
            .map(|m| (m.name_span.line, m.name.as_str()))
            .collect();
        starts.sort_unstable();
        let mut calls: HashMap<Option<&str>, Vec<&str>> = HashMap::new();
        for (line, range) in &own.at {
            let word = &own.text[range.clone()];
            if skipped.contains(word)
                && own
                    .members
                    .binary_search_by(|m| m.as_str().cmp(word))
                    .is_ok()
            {
                let at = starts.partition_point(|(l, _)| l <= line);
                let body = at.checked_sub(1).map(|k| starts[k].1);
                calls.entry(body).or_default().push(word);
            }
        }
        let mut queue: Vec<&str> = self
            .words
            .iter()
            .filter(|(file, _)| **file != lm.file)
            .flat_map(|(_, w)| w.members.iter().flat_map(|m| reached_by(m)))
            .chain(calls.remove(&None).unwrap_or_default())
            .collect();
        while let Some(name) = queue.pop() {
            if skipped.remove(name) {
                queue.extend(calls.remove(&Some(name)).unwrap_or_default());
            }
        }
        SkippedFns(skipped)
    }

    /// Record that `modules[module]` receives code whose names are all in `text` (a macro's output),
    /// as [`resolve_graph`] records the names in the sources: a macro can build a name that no source
    /// spells, and the body it reaches must be compiled. Every run of identifier characters counts as
    /// a name and as a member, so this can keep a body the program never reaches.
    pub fn note_words(&mut self, module: usize, text: &str) {
        let mut names: Vec<String> = text
            .split(|c| !crate::lexer::is_word(c))
            .filter(|w| !w.is_empty())
            .map(str::to_string)
            .collect();
        names.sort();
        names.dedup();
        let noted = Words {
            members: names,
            ..Words::default()
        };
        self.prelude_used.add(PreludeUse::named_in(text, &noted));
        let words = self.words.entry(self.modules[module].file).or_default();
        words.members.extend(noted.members.iter().cloned());
        words.members.sort();
        words.members.dedup();
        // Only a word that names a skipped fn can change the reach set.
        let mut reaches = false;
        for name in &noted.members {
            reaches |= self.skipped_fns.values().any(|s| s.skips(name))
                && !words
                    .at
                    .iter()
                    .any(|(_, r)| words.text[r.clone()] == **name);
            let start = words.text.len();
            words.text.push_str(name);
            // Line 0 is before every statement, so the word is a root of its module.
            words.at.push((0, start..words.text.len()));
        }
        if reaches {
            self.skipped_fns = unreached_std_fns(&self.modules, &self.entry, &self.words);
        }
        if let Some(spelled) = &mut self.spelled_members {
            spelled.extend(noted.members);
        }
    }

    /// Record that `modules[module]` got an import that its source does not have, of `member` or of a
    /// whole module: it now reaches a skipped fn that one of its words names.
    pub fn note_import(&mut self, module: usize, member: Option<&str>) {
        if let Some(member) = member {
            self.note_words(module, member);
        }
        let target = self.modules[module].imports.last().map(|ri| &ri.target);
        let target = self.modules.iter().find(|m| Some(&m.id) == target);
        let skipped = target.and_then(|m| self.skipped_fns.get(&m.file));
        let words = self.words.get(&self.modules[module].file);
        if let (Some(skipped), Some(words)) = (skipped, words)
            && words
                .at
                .iter()
                .any(|(_, r)| skipped.skips(&words.text[r.clone()]))
        {
            self.skipped_fns = unreached_std_fns(&self.modules, &self.entry, &self.words);
        }
    }

    /// TICKET-265 — the top-level fns of `lm` whose bodies are skipped; empty for a module the reach
    /// set does not gate.
    pub fn fn_skips(&self, lm: &LoadedModule) -> SkippedFns {
        self.skipped_fns.get(&lm.file).cloned().unwrap_or_default()
    }

    /// The modules whose import gives a type a method that the program's own code names after a `.`:
    /// `int` lists `Eq`, and only a loaded `std.cmp` gives it the default `ne`
    /// (`Checker::keep_loaded_defaults`). An import of `std.cmp`, or of a module that imports it, is
    /// then used although nothing names it. A type whose own module imports the protocol's home has
    /// the default anyway, so such a protocol (`Error`, `io.Reader`) brings nothing.
    pub fn default_bringers(&self) -> HashSet<&ModuleId> {
        let at: HashMap<&ModuleId, usize> = self
            .modules
            .iter()
            .enumerate()
            .map(|(i, m)| (&m.id, i))
            .collect();
        // Per module, itself and all it imports. Dependencies stand before their importers.
        let mut loads: Vec<HashSet<usize>> = Vec::with_capacity(self.modules.len());
        for (i, lm) in self.modules.iter().enumerate() {
            let mut all = HashSet::from([i]);
            for target in lm.imports.iter().filter_map(|r| at.get(&r.target)) {
                all.extend(loads.get(*target).into_iter().flatten());
            }
            loads.push(all);
        }
        let named = |name: &String| {
            self.modules.iter().filter(|m| !m.is_std()).any(|m| {
                self.words
                    .get(&m.file)
                    .is_some_and(|w| w.members.binary_search(name).is_ok())
            })
        };
        let listed_without = |protocol: &str, home: usize| {
            self.modules
                .iter()
                .zip(&loads)
                .filter(|(m, all)| m.is_std() && !all.contains(&home))
                .flat_map(|(m, _)| &m.ast.stmts)
                .any(|s| {
                    if let StmtKind::NativeStruct { protocols, .. }
                    | StmtKind::NativeEnum { protocols, .. }
                    | StmtKind::Struct { protocols, .. }
                    | StmtKind::Enum { protocols, .. } = &s.kind
                    {
                        return protocols.iter().any(|p| p.bound.name == protocol);
                    }
                    false
                })
        };
        let homes: Vec<usize> = (0..self.modules.len())
            .filter(|&i| {
                self.modules[i].is_std()
                    && self.modules[i].ast.stmts.iter().any(|s| {
                        if let StmtKind::Protocol { name, methods, .. } = &s.kind {
                            return methods.iter().any(|m| m.body.is_some() && named(&m.name))
                                && listed_without(name, i);
                        }
                        false
                    })
            })
            .collect();
        self.modules
            .iter()
            .zip(&loads)
            .filter(|(_, all)| homes.iter().any(|h| all.contains(h)))
            .map(|(m, _)| &m.id)
            .collect()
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
///    statements that are not top-level fns. [`JSON_DECODE_PARSE`] is a root of [`JSON_MODULE`],
///    and [`CODEC_JSON_DECODER`] of [`CODEC_MODULE`].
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
        if gated(m) && m.dotted == CODEC_MODULE {
            queue.push((i, CODEC_JSON_DECODER));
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

/// The declaration that `name` is in module `module`: the module that declares it, and its name there.
/// An imported name is a member of the module that imports it, so `import foo from a` may reach
/// `lib`'s `foo` through `a`'s own import. THE one walk of that chain; it ends, because an import cycle
/// is a resolver error. A name that no `from` import of `module` binds is `module`'s own.
pub fn declaring(graph: &ModuleGraph, module: usize, name: &str) -> (usize, String) {
    let (mut at, mut name) = (module, name.to_string());
    'hop: loop {
        for (member, bind, target) in from_binds(&graph.modules[at].imports) {
            if bind == name
                && let Some(home) = graph.modules.iter().position(|m| m.id == *target)
            {
                (at, name) = (home, member.to_string());
                continue 'hop;
            }
        }
        return (at, name);
    }
}

/// Every name that the `from` imports of a module bind, as `(member, bound name, target)`: the names
/// it re-exports, the `_` ones included. Not the import no one wrote ([`prelude_import`]), nor one that
/// a macro's splice added, whose `$` name no source can spell.
pub fn from_binds(imports: &[ResolvedImport]) -> impl Iterator<Item = (&str, &str, &ModuleId)> {
    imports
        .iter()
        .filter(|imp| !imp.span.is_nowhere())
        .flat_map(|imp| {
            let names = match &imp.import {
                Import::From { names, .. } => names.as_slice(),
                Import::Module { .. } | Import::Variants { .. } => &[],
            };
            names.iter().map(|(member, alias)| {
                let bind = alias.as_deref().unwrap_or(member);
                (member.as_str(), bind, &imp.target)
            })
        })
        .filter(|(_, bind, _)| !bind.starts_with('$'))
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

/// The import no one wrote that gives every module but the prelude the [`PRELUDE_TYPES`]:
/// `import Range, RecvError, Location, TrySendError from std.prelude`, with `prelude` the prelude's id.
/// `Span::NOWHERE` marks it as written by no one (no unused-import or duplicate diagnostic).
pub fn prelude_import(prelude: ModuleId) -> ResolvedImport {
    ResolvedImport {
        target: prelude,
        import: Import::From {
            path: vec!["std".to_string(), "prelude".to_string()],
            relative: None,
            names: PRELUDE_TYPES.map(|p| (p.name.to_string(), None)).to_vec(),
            name_spans: vec![Span::NOWHERE; PRELUDE_TYPES.len()],
            member_spans: vec![Span::NOWHERE; PRELUDE_TYPES.len()],
        },
        span: Span::NOWHERE,
    }
}

/// The one-module graph of the test entry points that take a parsed module (`checker::check`,
/// `compiler::compile_module_standalone`): `stmts` as the entry `<main>` (file 0), after the
/// always-linked prelude as [`build_graph`] loads it (read once per process). The entry imports
/// what a real entry imports implicitly ([`prelude_import`]). With no source text to read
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
        words: HashMap::new(),
        packages: PackageSet::default(),
        sources: Sources::default(),
        modules: vec![
            prelude.clone(),
            LoadedModule {
                id,
                dotted: Vec::new(),
                ast: Module {
                    stmts: stmts.to_vec(),
                    doc: None,
                },
                file: 0,
                imports: vec![prelude_import(prelude.id.clone())],
                native: None,
            },
        ],
    }
}

/// One user type's identity key (see [`user_type_keys`]).
pub struct UserTypeKey {
    /// The index in `graph.modules` of a module that has the type as a member: the declaring one, or
    /// one that imports it.
    pub module: usize,
    /// The type's name in that module.
    pub name: String,
    /// `<module-key>::Name`.
    pub key: String,
    /// A protocol (no runtime layout) rather than a struct, enum or alias.
    pub is_protocol: bool,
}

/// THE one derivation of a user type's identity key, `<module-key>::Name` over [`module_keys`]: every
/// struct, enum, alias and protocol declared in a user module. Std and native modules declare none
/// here (their types keep their bare names). The checker keys all of them; the compiler keys the
/// three kinds with a runtime layout. A module that imports a type has a row with the SAME key under
/// the name it binds, so `a.P` and `lib.P` are one type.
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
    let own: HashMap<(usize, &str), usize> = out
        .iter()
        .enumerate()
        .map(|(row, k)| ((k.module, k.name.as_str()), row))
        .collect();
    let mut imported = Vec::new();
    for (idx, lm) in graph.modules.iter().enumerate() {
        for (_, bind, _) in from_binds(&lm.imports) {
            let (home, name) = declaring(graph, idx, bind);
            let (key, is_protocol) = match own.get(&(home, name.as_str())) {
                Some(&row) => (out[row].key.clone(), out[row].is_protocol),
                // A std type's key is its bare name, which a rename hides.
                None if bind != name && graph.modules[home].is_std() => (name, false),
                None => continue,
            };
            imported.push(UserTypeKey {
                module: idx,
                name: bind.to_string(),
                key,
                is_protocol,
            });
        }
    }
    out.extend(imported);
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
/// found → the entry's own directory. The walk needs the full path: a relative one has no parents
/// above the current directory.
pub fn find_root(entry: &Path) -> PathBuf {
    let start = dir_of(&abs(entry));
    let mut dir = Some(start.as_path());
    while let Some(d) = dir {
        if d.join("chezzi.toml").is_file() {
            return d.to_path_buf();
        }
        dir = d.parent();
    }
    start
}

/// The directory of the absolute path `entry`, without `..` in it.
fn dir_of(entry: &Path) -> PathBuf {
    let dir = entry.parent().unwrap_or(entry);
    // `parent()` of `a/..` is `a`, a child. Only the OS knows what `..` after a symlink is.
    if dir
        .components()
        .any(|c| c == std::path::Component::ParentDir)
    {
        return canonical_or_abs(dir);
    }
    dir.to_path_buf()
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
/// stdlib against the CWD and then hard-fail, since the override is exclusive. A built program has the
/// stdlib it was checked with, so it does not read the variable.
pub fn std_override_root() -> Option<PathBuf> {
    if bundle::installed().is_some() {
        return None;
    }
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
    /// The module has two files; the text names them.
    TwoFiles(String),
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
    let rel = paths::locate_std(&dotted[1..]).map_err(StdMiss::TwoFiles)?;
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
        StdMiss::TwoFiles(files) => two_files_message(dotted, files),
        StdMiss::NotStd | StdMiss::NoSuchModule => format!(
            "cannot find module '{}' (no such module in the stdlib)",
            dotted_label(dotted)
        ),
    }
}

/// The diagnostic for a module with two files, which `files` names.
fn two_files_message(dotted: &[String], files: &str) -> String {
    format!("import '{}' is ambiguous: {files}", dotted_label(dotted))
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
    if bundle::installed().is_some() {
        return false; // a bundle holds no std file
    }
    match (p.canonicalize(), std_root().canonicalize()) {
        (Ok(pc), Ok(rc)) => pc.starts_with(&rc),
        _ => false,
    }
}

/// Replace each `extern "name"` whose name this package declares in `[libraries]` with the
/// absolute `.so` path. A name the package does not declare (`libc`, `libm`, a system library)
/// stays the literal the user wrote, so `dlopen` resolves it exactly as before.
fn rewrite_library_refs(ast: &mut Module, package: &Package) {
    for stmt in &mut ast.stmts {
        if let StmtKind::Extern { lib, .. } = &mut stmt.kind
            && let Some(path) = package.library(lib)
        {
            *lib = path.to_string_lossy().into_owned();
        }
    }
}

/// Build the dependency graph rooted at `entry`: read, lex, and parse the entry and every
/// transitively imported module; detect cycles; return modules in a stable load order
/// (dependencies before dependents — reverse-postorder DFS, entry last).
pub fn build_graph(entry: &Path) -> Result<ModuleGraph, ResolveError> {
    build_graph_impl(entry, None, None, None)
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
    build_graph_impl(entry, entry_source, None, None)
}

/// Like [`build_graph_with_entry_source`], but also pins the module-graph root. The CLI does not
/// call it: it goes through [`build_graph_with_expander`].
pub fn build_graph_with_entry_source_and_root(
    entry: &Path,
    entry_source: Option<String>,
    root: Option<PathBuf>,
) -> Result<ModuleGraph, ResolveError> {
    build_graph_impl(entry, entry_source, root, None)
}

/// Like [`build_graph`], with a pinned root and the package roots a dependency-aware caller resolved.
/// `root` must be the entry package's root; `packages` must contain it. Only tests call it.
pub fn build_graph_with_root_and_packages(
    entry: &Path,
    root: PathBuf,
    packages: PackageSet,
) -> Result<ModuleGraph, ResolveError> {
    build_graph_impl(entry, None, Some(root), Some(packages))
}

/// Shared body of [`build_graph`] and its variants.
/// `root_override` pins the project root (the "one root per run" invariant); `None` derives it by
/// walking up from the entry file ([`find_root`], nearest-marker — the correct/conventional file-run
/// behavior). Every caller routes through the SAME [`Builder`], so cycle detection and
/// `MAX_IMPORT_DEPTH` apply identically no matter how the root was chosen.
fn build_graph_impl(
    entry: &Path,
    entry_source: Option<String>,
    root_override: Option<PathBuf>,
    packages: Option<PackageSet>,
) -> Result<ModuleGraph, ResolveError> {
    finish_graph(resolve_graph(entry, entry_source, root_override, packages)?)
}

/// The first half of [`build_graph_impl`] — no desugar, so [`build_graph_with_expander`] can rewrite
/// the AST first.
pub(super) fn resolve_graph(
    entry: &Path,
    entry_source: Option<String>,
    root_override: Option<PathBuf>,
    packages: Option<PackageSet>,
) -> Result<ModuleGraph, ResolveError> {
    let entry_abs = abs(entry);
    let project_root = root_override.unwrap_or_else(|| find_root(&entry_abs));
    let std_root = std_root();
    let entry_id = ModuleId(canonical_or_abs(&entry_abs));
    let entry_override = entry_source.map(|s| (entry_id.clone(), s));
    // A caller that resolved dependencies passes its set; every other caller gets the single-root
    // set, which makes the old behavior exact (`PackageSet::of` returns the entry package for every
    // path under the root and for the embedded stdlib).
    let packages = packages.unwrap_or_else(|| PackageSet::single(project_root.clone()));
    let mut b = Builder {
        project_root,
        packages,
        std_root,
        visited: HashMap::new(),
        on_stack: Vec::new(),
        order: Vec::new(),
        entry_override,
        max_depth: MAX_IMPORT_DEPTH,
        file_seq: std::cell::Cell::new(STD_FILE_IDS),
        prelude_named: std::cell::Cell::new(PreludeUse::default()),
        words: std::cell::RefCell::new(HashMap::new()),
        sources: Sources::default(),
    };
    // An entry outside the root was reached through a link: note its path below the root.
    if !entry_id.0.starts_with(&b.project_root) {
        let root = canonical_or_abs(&b.project_root);
        let below = |dir: &&Path| canonical_or_abs(dir) == root;
        let entry_dir = dir_of(&entry_abs);
        if let Some(dir) = entry_dir.ancestors().find(below) {
            let rel = entry_dir
                .strip_prefix(dir)
                .expect("a path starts with its ancestor")
                .join(entry_abs.file_name().unwrap_or_default());
            b.sources.note(b.project_root.join(rel), &entry_id.0);
        }
    }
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
    let prelude_id = b.prelude_id();
    b.visit(&prelude_id, &prelude_path, None, Span::RUNTIME)?;
    b.visit(&entry_id, &[], None, Span::RUNTIME)?;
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
        words,
        packages: b.packages,
        sources: b.sources,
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
    // declares no tests — re-evaluate if a side-effecting always-linked stub is ever added.
    if let Some(pos) = graph.modules.iter().position(|m| m.id == graph.entry)
        && pos != graph.modules.len() - 1
    {
        let e = graph.modules.remove(pos);
        graph.modules.push(e);
    }
    Ok(graph)
}

/// The second half of [`build_graph_impl`]: desugar, attributing any failure to its module.
pub(super) fn finish_graph(mut graph: ModuleGraph) -> Result<ModuleGraph, ResolveError> {
    // Normalize named/default call arguments into positional ones, so the checker and the VM
    // consume an identical, already-desugared AST.
    crate::desugar::run(&mut graph).map_err(|mut e| {
        // Desugar has no `Builder` in scope to attribute a failure through — but the graph it failed
        // on is right here, fully built, so a scan by `span.file` (same rule as
        // `vm::op::Program::file_path`: ids are DFS pre-order, `modules` is deps-first post-order, so
        // this MUST scan, never index) recovers the same path a resolve/lex/parse error would have
        // carried.
        e.span = e.span.in_copy(0);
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
    /// Every package this program can reach. `of(path)` is the package that owns a module.
    packages: PackageSet,
    std_root: PathBuf,
    /// Fully emitted modules (dedup / run-once parse).
    visited: HashMap<ModuleId, ()>,
    /// Modules currently being processed (cycle detection), with their dotted labels.
    on_stack: Vec<(ModuleId, Vec<String>)>,
    order: Vec<LoadedModule>,
    /// Monotonic source of [`LoadedModule::file`] ids. A `Cell` because `parse` runs from `&self`
    /// contexts; the first module lexed gets 1, so 0 stays the synthesized/standalone sentinel.
    file_seq: std::cell::Cell<u32>,
    /// TICKET-255 — the prelude types whose words a non-prelude module's source holds. Feeds
    /// [`ModuleGraph::prelude_used`].
    prelude_named: std::cell::Cell<PreludeUse>,
    /// TICKET-265 — each parsed module's identifier words with their lines ([`lexer::ident_words`]),
    /// keyed by file id. Feeds [`ModuleGraph::skipped_fns`].
    words: std::cell::RefCell<HashMap<u32, Words>>,
    /// Feeds [`ModuleGraph::sources`].
    sources: Sources,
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
    /// path a caller in that position ever needs (W8-15/W8-17a).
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

    /// The package that owns `module_path` (longest root prefix).
    fn package_of(&self, module_path: &Path) -> &Package {
        self.packages.of(module_path)
    }

    /// Map an import written in `importer` to its file.
    ///
    /// `std.*` is resolved first, from the embedded stdlib, in every package. Otherwise a direct
    /// dependency alias is stripped and the rest resolves under that dependency's root; every other
    /// import resolves under the importer's own package root, a `relative` one always. No guessing.
    /// `Err` names the two files of an ambiguous module.
    fn module_file_for(
        &self,
        importer: &ModuleId,
        path: &[String],
        relative: Option<usize>,
    ) -> Result<PathBuf, String> {
        if path.first().map(String::as_str) == Some("std") {
            return module_file(path, &self.project_root, &self.std_root);
        }
        let pkg = self.package_of(&importer.0);
        if relative.is_none()
            && let Some((head, rest)) = path.split_first()
            && let Some(dep_root) = pkg.dep(head)
        {
            return if rest.is_empty() {
                paths::locate_dependency(dep_root, head)
            } else {
                paths::locate(dep_root, rest)
            };
        }
        paths::locate(&pkg.root, path)
    }

    /// The id of `std.prelude`.
    fn prelude_id(&self) -> ModuleId {
        ModuleId(canonical_or_abs(&self.std_root.join("prelude.chz")))
    }

    /// Whether `name` is a module head in `module_path`'s package: a direct dependency alias, or a
    /// module at the package root. The parser asks this to decide "a module wins over an enum
    /// variant" for `import X from name`.
    fn name_is_module_head(&self, module_path: &Path, name: &str) -> bool {
        let pkg = self.package_of(module_path);
        pkg.dep(name).is_some() || paths::is_module(&pkg.root, &[name.to_string()])
    }

    /// Why a missing module's head is not importable here, when it is another package's alias: a
    /// transitive dependency is not mounted in a consumer.
    fn transitive_alias_hint(
        &self,
        module_path: &Path,
        path: &[String],
        relative: Option<usize>,
    ) -> String {
        let Some(head) = path.first().filter(|_| relative.is_none()) else {
            return String::new();
        };
        let pkg = self.package_of(module_path);
        if pkg.dep(head).is_some() {
            return String::new();
        }
        let Some(owner) = self
            .packages
            .packages
            .iter()
            .find(|p| p.root != pkg.root && p.dep(head).is_some())
        else {
            return String::new();
        };
        let via = pkg
            .deps
            .iter()
            .find(|(_, root)| *root == owner.root)
            .map(|(alias, _)| alias.as_str());
        match via {
            Some(alias) => format!(
                "; '{head}' is not a direct dependency of this package (it is declared by '{alias}')"
            ),
            None => format!("; '{head}' is not a direct dependency of this package"),
        }
    }

    /// The fix for an import of the module `path`, missing at `file`, when something near it is meant: a
    /// file beside the importer, a directory without a front file, or a module above the root.
    fn near_miss_hint(&self, file: &Path, path: &[String], relative: Option<usize>) -> String {
        let Some(importer) = self.importer_path() else {
            return String::new();
        };
        let pkg = self.package_of(&importer);
        if relative.is_none()
            && let Some(path) = paths::beside(&importer, &pkg.root, path)
        {
            return format!("; it is beside this file: write `{path}`");
        }
        // `import dep` never names a directory in the dependency.
        let bare_dep = relative.is_none() && path.len() == 1 && pkg.dep(&path[0]).is_some();
        let dir = file.with_extension("");
        if !bare_dep && dir.is_dir() {
            return format!(
                "; to import the directory {}, add a mod.chz to it",
                dir.display()
            );
        }
        self.missing_root_hint(path, relative)
    }

    /// Why a missing module may be there after all: with no `chezzi.toml` the root is only the directory
    /// of the entry file, so an import path from a directory above it names nothing.
    fn missing_root_hint(&self, path: &[String], relative: Option<usize>) -> String {
        let Some(importer) = self.importer_path().filter(|_| relative.is_none()) else {
            return String::new();
        };
        let root = &self.package_of(&importer).root;
        if root.join("chezzi.toml").is_file() {
            return String::new();
        }
        let root = canonical_or_abs(root);
        let above = root
            .ancestors()
            .skip(1)
            .find(|dir| paths::is_module(dir, path));
        let fix = above.map_or(String::new(), |dir| {
            format!(
                "; add a chezzi.toml in {}, which has this module",
                dir.display()
            )
        });
        format!(
            "; no chezzi.toml was found, so imports start in the directory of the entry file, {}{fix}",
            root.display()
        )
    }

    /// Load module `id` and what it imports. `dotted`, `relative` and `import_span` are of the import
    /// that names it.
    fn visit(
        &mut self,
        id: &ModuleId,
        dotted: &[String],
        relative: Option<usize>,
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
                Err(
                    miss @ (StdMiss::NoSuchModule
                    | StdMiss::TwoFiles(_)
                    | StdMiss::OverrideRead { .. }),
                ) => {
                    return Err(ResolveError {
                        message: prefix(&importer, std_miss_message(dotted, &miss)),
                        span: import_span,
                        module: Some(dotted_label(dotted)),
                        path: self.importer_path(),
                    });
                }
                Err(StdMiss::NotStd) => bundle::read(&id.0).map_err(|_| ResolveError {
                    message: prefix(
                        &importer,
                        format!(
                            "cannot find module '{}' (looked for {}){}{}",
                            dotted_label(dotted),
                            id.0.display(),
                            self.transitive_alias_hint(&id.0, dotted, relative),
                            self.near_miss_hint(&id.0, dotted, relative)
                        ),
                    ),
                    span: import_span,
                    module: Some(dotted_label(dotted)),
                    path: self.importer_path(),
                })?,
            },
        };
        // `id.0` (this module's own path), NOT `importer_path()`: a lex/parse failure here is in
        // THIS module's own source, whose `file` id `parse` is about to assign — `parse` itself has
        // no `id` in scope to attribute it (it only takes `source`/`dotted`), so the caller fills it
        // in on the way back out.
        let std_file = is_std_file(dotted, &id.0);
        let (mut ast, file) = self
            .parse(&source, dotted, std_file, &id.0)
            .map_err(|mut e| {
                e.path = Some(id.0.clone());
                e
            })?;
        if !std_file {
            rewrite_library_refs(&mut ast, self.package_of(&id.0));
            self.sources.texts.insert(id.0.clone(), source);
        }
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
            let (path, relative) = import_path(&import);
            let path_error = |message: String| ResolveError {
                message: prefix(dotted, message),
                span,
                module: Some(dotted_label(&path)),
                path: Some(id.0.clone()),
            };
            if let Some(message) = paths::front_file_error(&path, relative) {
                return Err(path_error(message));
            }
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
                    message: prefix(&importer, STD_RESERVED.into()),
                    span,
                    module: Some(dotted_label(&path)),
                    path: self.importer_path(),
                });
            }
            // A dependency alias that also resolves as a local path is ambiguous, never silently
            // one or the other: adding a local module later must not change what the import meant.
            let pkg = self.package_of(&id.0);
            if let Some((head, _rest)) = path.split_first()
                && relative.is_none()
                && path.first().map(String::as_str) != Some("std")
                && pkg.dep(head).is_some()
                && (paths::is_module(&pkg.root, &path)
                    || paths::is_module(&pkg.root, std::slice::from_ref(head)))
            {
                return Err(ResolveError {
                    message: format!(
                        "import '{}' is ambiguous: '{}' is both a dependency and a module in this package",
                        dotted_label(&path),
                        head
                    ),
                    span,
                    module: Some(dotted_label(&path)),
                    path: self.importer_path(),
                });
            }
            let file = self
                .module_file_for(id, &path, relative)
                .map_err(|files| path_error(two_files_message(&path, &files)))?;
            let target = ModuleId(canonical_or_abs(&file));
            self.sources.note(normalize(&file), &target.0);
            self.visit(&target, &path, relative, span)?;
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
        self.add_passed_on(&mut resolved);
        // TICKET-253: the [`PRELUDE_TYPES`] (`Range`, `RecvError`, `Location`, `TrySendError`) are types of
        // `std.prelude` that every module sees with no `import` line. The one seam that makes it so:
        // each module but the prelude itself resolves the import `import Range, RecvError, Location,
        // TrySendError from std.prelude`, so the checker, compiler and VM carry the types through the ordinary
        // from-import path. `Span::NOWHERE` marks it as written by no one.
        if dotted != ["std".to_string(), "prelude".to_string()] {
            resolved.push(prelude_import(self.prelude_id()));
        }
        self.on_stack.pop();
        Ok(resolved)
    }

    /// The modules that `front` passes on, by name. None when it is no front file.
    fn passed_on_by<'a>(
        &'a self,
        front: &'a ModuleId,
    ) -> impl Iterator<Item = (&'a str, &'a ResolvedImport)> {
        let module = self.order.iter().find(|m| m.id == *front);
        let imports = module.into_iter().flat_map(|m| &m.imports);
        imports.filter_map(|import| Some((passed_on(&front.0, import)?, import)))
    }

    /// Bind the modules that each front file in `imports` passes on ([`passed_on`]) under the name that
    /// binds the front file: `s.circle` for `import shapes as s`. It takes that name from the full path
    /// of another module: after `import lib.shapes`, `shapes` is `lib/shapes`.
    fn add_passed_on(&self, imports: &mut Vec<ResolvedImport>) {
        let bind = |import: &Import| match import {
            Import::Module { path, alias, .. } => alias.as_ref().or(path.last()).cloned(),
            Import::From { .. } | Import::Variants { .. } => None,
        };
        // The dotted names that a front file bound under another path than its own takes.
        let taken: Vec<String> = imports
            .iter()
            .filter_map(|i| match &i.import {
                Import::Module { path, .. } => {
                    let name = bind(&i.import)?;
                    if crate::ast::is_full_path_bind(&name) || path[..] == [&*name] {
                        return None;
                    }
                    Some((name, &i.target))
                }
                Import::From { .. } | Import::Variants { .. } => None,
            })
            .flat_map(|(name, front)| {
                let children = self.passed_on_by(front);
                children.map(move |(child, _)| format!("{name}.{child}"))
            })
            .collect();
        imports.retain(|i| {
            let name = bind(&i.import).unwrap_or_default();
            let is_below = |taken: &String| {
                name.strip_prefix(taken)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
            };
            !taken.iter().any(is_below)
        });
        let mut bound: HashSet<String> = imports.iter().filter_map(|i| bind(&i.import)).collect();
        // An added import can be of a front file too.
        let mut at = 0;
        while let Some(front) = imports.get(at).cloned() {
            at += 1;
            let (Some(name), Import::Module { path, .. }) = (bind(&front.import), &front.import)
            else {
                continue;
            };
            for (child, import) in self.passed_on_by(&front.target) {
                let alias = format!("{name}.{child}");
                if bound.insert(alias.clone()) {
                    imports.push(ResolvedImport {
                        target: import.target.clone(),
                        import: Import::Module {
                            path: path.iter().cloned().chain([child.to_string()]).collect(),
                            relative: None,
                            alias: Some(alias),
                            name_span: Span::default(),
                        },
                        span: front.span,
                    });
                }
            }
        }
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
        let (ast, file) = self.parse(&source, &dotted, true, &id.0).map_err(|mut e| {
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
    /// modules — see the [`Span`] doc and W7-49.
    fn parse(
        &self,
        source: &str,
        dotted: &[String],
        std_file: bool,
        module_path: &Path,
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
        assert!(
            file < 1 << crate::lexer::SOURCE_FILE_BITS,
            "too many modules"
        );
        self.file_seq.set(file);
        let (mut ast, words) = lex_and_parse(source, dotted, file, &|x: &str| {
            !std_file && self.name_is_module_head(module_path, x)
        })?;
        self.resolve_relative_paths(&mut ast, dotted, std_file, module_path)?;
        if dotted != ["std", "prelude"] {
            self.note_prelude_named(PreludeUse::named_in(source, &words));
        }
        self.words.borrow_mut().insert(file, words);
        Ok((ast, file))
    }

    /// Write the path from the root into each relative import of `ast`, the module at `module_path`.
    fn resolve_relative_paths(
        &self,
        ast: &mut Module,
        dotted: &[String],
        std_file: bool,
        module_path: &Path,
    ) -> Result<(), ResolveError> {
        for stmt in &mut ast.stmts {
            let (StmtKind::Import(Import::Module {
                path,
                relative: Some(added),
                ..
            })
            | StmtKind::Import(Import::From {
                path,
                relative: Some(added),
                ..
            })) = &mut stmt.kind
            else {
                continue;
            };
            let root = &self.package_of(module_path).root;
            let message = if std_file {
                STD_RESERVED.to_string()
            } else if let Some(dir) = paths::relative_prefix(module_path, root) {
                *added = dir.len();
                path.splice(0..0, dir);
                if path[0] != "std" {
                    continue;
                }
                STD_RESERVED.to_string()
            } else {
                format!(
                    "cannot import '{}': {} is not under the project root {}",
                    crate::ast::written_path(path, Some(*added)),
                    module_path.display(),
                    root.display()
                )
            };
            return Err(ResolveError {
                message: prefix(dotted, message),
                span: stmt.span,
                module: opt_label(dotted),
                // The caller fills it in, as for a parse error.
                path: None,
            });
        }
        Ok(())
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
    /// The prelude types whose words the source holds (none for the prelude).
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
    let rel = paths::locate_std(&dotted[1..]).ok()?;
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

/// The methods that a member spelled `member` can name: itself, and the static conversion that
/// `x.into[T]()` runs on its target with no source that spells it.
fn reached_by(member: &str) -> impl Iterator<Item = &str> {
    std::iter::once(member).chain(crate::checker::derived_from(member))
}

/// The names of the bodied methods of the `native struct` and `native enum` decls of `module`, sorted
/// and deduped.
fn native_body_names(module: &Module) -> Vec<String> {
    let mut names: Vec<String> = native_bodies(module).map(|m| m.name.clone()).collect();
    names.sort();
    names.dedup();
    names
}

/// The bodied methods of the `native struct` and `native enum` decls of `module`, in source order.
fn native_bodies(module: &Module) -> impl Iterator<Item = &crate::ast::FnDecl> {
    module
        .stmts
        .iter()
        .filter_map(|s| {
            if let StmtKind::NativeStruct { bodied_methods, .. }
            | StmtKind::NativeEnum { bodied_methods, .. } = &s.kind
            {
                Some(bodied_methods)
            } else {
                None
            }
        })
        .flatten()
}

/// The bodied methods of the embedded prelude's `native struct` and `native enum` decls (`int.from`,
/// `Option.unwrap`):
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
        .chain(std_embed::module_of(rel).split('.').map(str::to_string))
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
/// source, so a dotted one can never collide with a user name. `None` for any other import: `import .b`
/// binds only `b`.
fn full_path_import(import: &Import) -> Option<Import> {
    match import {
        Import::Module {
            path,
            relative: None,
            alias: None,
            name_span,
        } if path.len() >= 2 => Some(Import::Module {
            path: path.clone(),
            relative: None,
            alias: Some(path.join(".")),
            name_span: *name_span,
        }),
        Import::Module { .. } | Import::From { .. } | Import::Variants { .. } => None,
    }
}

/// The error of an import of `std` itself, and of a relative path that lands in it.
const STD_RESERVED: &str = "'std' is a reserved namespace (import a submodule, e.g. 'std.math')";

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
                ..
            } if is_std_namespace_from(&path) => {
                for (i, (member, alias)) in names.into_iter().enumerate() {
                    let bound = alias.unwrap_or_else(|| member.clone());
                    if bound == member && plain.remove(&member) {
                        continue;
                    }
                    out.push((
                        Import::Module {
                            path: vec!["std".to_string(), member],
                            relative: None,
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

/// The path of an import and its [`Import::Module::relative`].
fn import_path(import: &Import) -> (Vec<String>, Option<usize>) {
    match import {
        Import::Module { path, relative, .. } | Import::From { path, relative, .. } => {
            (path.clone(), *relative)
        }
        // A variant import names an enum of the importing file, never a module.
        Import::Variants { .. } => (Vec::new(), None),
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

/// Make a path absolute (without requiring it to exist). A path in a bundle stays relative.
fn abs(p: &Path) -> PathBuf {
    if p.is_absolute() || bundle::installed().is_some() {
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
    if bundle::installed().is_some() {
        return bundle::follow(normalize(p));
    }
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
mod tests;
