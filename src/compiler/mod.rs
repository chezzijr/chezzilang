//! Bytecode compiler (M5): lowers a resolved module graph (or a single `Module`) to a [`Program`]
//! of function prototypes for the stack VM. The compiler is the *only* place that knows about slots
//! — locals resolve to operand-stack slots, and (M19 Phase 2b) module globals resolve to stable
//! per-module global slots here; the rest (struct/variant names, builtins) is resolved by name,
//! in a fixed lookup order the VM reproduces exactly.
//!
//! Two passes:
//!   1. **Hoist** — register every module's struct / enum declarations into the program-global
//!      type tables (with the "type already defined" collision rule), plus the built-in
//!      `Ok`/`Err`/`Some`/`None` variants.
//!   2. **Compile** — for each module emit a `<toplevel>` proto (top-level `fn`s hoisted first so
//!      forward references resolve) and one proto per `fn` / method / closure.

use crate::ast::{
    AssignOp, BinaryOp, Block, Chunk, ClosureBody, DeferTarget, Expr, ExprKind, FnDecl, Import,
    LitPattern, MatchArm, MatchExprArm, Module, Pattern, Span, SpawnTarget, Stmt, StmtKind, Type,
    WaitArmKind,
};
use crate::base::builtin::Builtin;
use crate::base::module_id::ResolvedImport;
use crate::base::op::{
    AssertCmp, CapEntry, CapSrc, CffiDef, CompileError, LIFECYCLE_HOOKS, ModuleProto, NO_IC, Op,
    Program, ProtoId, StructDef, SuiteInfo, VariantDef,
};
use crate::native::cffi::CType;
use crate::resolver::ModuleGraph;
use std::collections::HashMap;
use std::collections::HashSet;

mod assign;
mod call;
mod capture;
mod derive;
mod expr;
mod fn_body;
mod loops;
mod pattern;
mod peephole;
mod stmt;
mod witness;
pub use capture::free_reads;
pub(crate) use capture::*;
mod fncomp;
use fncomp::*;
#[cfg(test)]
pub(crate) mod run_for_tests;
#[cfg(test)]
mod tests;

/// M24 — the UNSPELLABLE local name holding the runtime type witness for the slot tagged `t`
/// (`crate::checker::witness_tag`). `$` is not
/// an identifier character, so no source binding can shadow or read it.
fn witness_local(t: &str) -> String {
    format!("{WITNESS_PREFIX}{t}")
}

/// The prefix of every [`witness_local`] name — the marker a capture-entry filter matches on.
const WITNESS_PREFIX: &str = "$w:";

/// M24 Task 4 — where a frame keeps the hidden witness for a type param: its own trailing `$w:T`
/// parameter, or a capture of the enclosing frame's.
#[derive(Clone, Copy)]
enum WitnessRef {
    /// A plain, never-boxed local slot (`$w:T` cannot be in `boxed_names` — it is unspellable).
    Local(usize),
    /// A positional capture slot, holding the witness `str` RAW (not a cell) — see
    /// [`Compiler::with_witness_captures`], which snapshots the local's value, not a cell handle.
    Captured(u32),
}

/// W7-49 — a checker→compiler side-table key that was asked to hold two DIFFERENT decisions stops
/// the build. Refusing to compile is the whole point: the backend is type-blind, so an aliased key
/// means it would apply one expression's decision to another — a silent wrong VALUE under a green
/// `chezzi check`. First conflict wins (they share one cause).
fn reject_table_conflicts(conflicts: crate::checker::TableConflicts) -> Result<(), CompileError> {
    match conflicts.into_iter().next() {
        Some((span, message)) => Err(CompileError { message, span }),
        None => Ok(()),
    }
}

/// Resolve the module graph of the file at `entry` (`root` pins the graph root, as in
/// [`crate::resolver::build_graph_with_entry_source_and_root`]) and compile it. A resolve error
/// becomes a `CompileError` at its span. The one way from an entry path to a [`Program`].
pub fn compile_entry_file(
    entry: &std::path::Path,
    root: Option<std::path::PathBuf>,
) -> Result<Program, CompileError> {
    let graph = crate::resolver::build_graph_with_entry_source_and_root(entry, None, root)
        .map_err(|e| CompileError {
            message: e.message,
            span: e.span,
        })?;
    compile_graph(&graph)
}

/// Compile a whole resolved module graph in dependency order.
pub fn compile_graph(graph: &ModuleGraph) -> Result<Program, CompileError> {
    let mut c = Compiler::new();
    c.unused_prelude_types = graph.prelude_used.unused();
    // FFI ROOT FIX (fix4): resolve every extern fn's C signature ONCE in the checker (module-scoped,
    // every alias spelling), then lower each extern from that table — never re-resolving alias names
    // in the backend's flat bare map (the collision whack-a-mole's root). Keyed by graph module idx.
    let (externs, tables) = crate::checker::resolve_compile_tables(graph);
    c.extern_sigs = externs;
    // Swift-style keyword args through a function VALUE: the checker resolves each value+keyword call
    // to a positional slot permutation (module-scoped, keyed like extern sigs); the value path lowers
    // it to a plain positional `Op::Call`, so the runtime ABI stays positional.
    // M24 rides the same pass: the witness table says which generic fns take hidden trailing
    // witness params and what fills each witness at each call site. The compiler CONSUMES it — it
    // never re-derives which protocols carry a static requirement (that resolves through
    // imports/aliases/embeds, which is checker work).
    let (kw, wt, ct, ns, rc, conflicts, rs, nf, wr, ht, hc, fw, lp, ov, dv) = tables;
    reject_table_conflicts(conflicts)?;
    c.hook_table = ht;
    c.hook_calls = hc;
    c.field_widths = fw;
    c.listed_protocols = lp;
    c.default_overrides = ov;
    c.derived = dv;
    c.fall_off = nf;
    c.call_plans = kw;
    c.witnesses = wt;
    c.carriers = ct;
    c.sum_seeds = ns;
    c.resolutions = rs;
    c.ret_coerce = rc;
    c.wraps = wr;
    // Pass 0: collision pre-pass — assign runtime keys for module-scoped user types. A type name
    // declared in exactly one module keeps its BARE name (the common case → unchanged Display/print
    // output); a name declared in ≥2 modules that are BOTH in the program is disambiguated (the
    // first/entry-most keeps bare, the rest get `<dotted.path>::Name`).
    c.assign_type_keys(graph);
    // Pass 1: hoist all type declarations across every module. (No flat alias gather: the multi-file
    // path lowers every extern type from the checker-resolved, module-scoped `extern_sigs` table.)
    for (idx, lm) in graph.modules.iter().enumerate() {
        c.hoist_types(idx, &lm.ast.stmts)?;
    }
    let entry_idx = graph.modules.len().saturating_sub(1);
    let binds = crate::resolver::graph_global_binds(graph);
    // Pass 2: compile each module's toplevel + functions. The entry module is last (deps first);
    // only its `test fn`s / suites are recorded for `chezzi test` discovery.
    for (idx, lm) in graph.modules.iter().enumerate() {
        c.skip_fns = graph.fn_skips(lm);
        c.native_body_skips = graph.native_body_skips(lm);
        let toplevel =
            c.compile_module(idx, &lm.ast, &lm.imports, idx == entry_idx, &binds[idx])?;
        let global_slots = std::mem::take(&mut c.global_slots);
        let let_lines = std::mem::take(&mut c.global_let_lines);
        debug_assert_eq!(let_lines.len(), global_slots.len());
        c.program.modules.push(ModuleProto {
            id: lm.id.clone(),
            label: lm.label(),
            toplevel,
            imports: lm.imports.clone(),
            native: lm.native,
            std: lm.is_std(),
            global_slots,
            let_lines,
            file: lm.file,
        });
    }
    // Pass 2.5: compile every protocol default ONCE, now that `program.modules` holds each module's
    // globals (a default body may read `json.decode`'s `parse` slot). The prelude's native structs
    // list protocols declared in std modules the graph loads after it, so defaults are compiled
    // before any inherited row is applied below.
    for (idx, lm) in graph.modules.iter().enumerate() {
        c.compile_module_defaults(
            idx,
            lm,
            &binds[idx],
            idx == entry_idx,
            graph.spelled_members.as_ref(),
        )?;
    }
    // A protocol default is reachable from a module compiled BEFORE it (UFCS, a protocol-typed
    // receiver's default). The shared proto exists only now, so register its provider entry under
    // the unspellable name the checker's `ProtocolMember` resolution carries.
    let default_providers: Vec<(String, ProtoId)> = c
        .protocol_defaults
        .iter()
        .map(|((protocol, method), &pid)| {
            (
                crate::base::provider_name::protocol_default_provider(protocol, method),
                pid,
            )
        })
        .collect();
    for (name, pid) in default_providers {
        let home = c.program.proto_home.get(pid).copied().unwrap_or_default();
        c.provider_defs.insert(name, (pid, home));
    }
    // Each override joins the type's method map a second time, under the default's own name: that is
    // the name a call through the protocol sends.
    for (key, overrides) in std::mem::take(&mut c.default_overrides) {
        let methods = match c.program.structs.get_mut(&key) {
            Some(def) => Some(&mut def.methods),
            None => c.program.enum_methods.get_mut(&key),
        };
        let Some(methods) = methods else {
            continue;
        };
        for (protocol, m) in overrides {
            if let Some(&pid) = methods.get(&m) {
                let name = crate::base::provider_name::protocol_default_provider(&protocol, &m);
                methods.insert(name, pid);
            }
        }
    }
    // A default the type did not write joins its method map, pointing at the shared proto. Own
    // methods were inserted in Pass 2, so `entry` keeps an override.
    for p in std::mem::take(&mut c.pending_inheritance) {
        let inherited = c.inherited_defaults_of(&p.listed);
        if inherited.is_empty() {
            continue;
        }
        match p.slot {
            InheritSlot::Struct(key) => {
                let def = c.program.structs.get_mut(&key).expect("hoisted");
                for (m, pid) in inherited {
                    def.methods.entry(m).or_insert(pid);
                }
            }
            InheritSlot::Enum(key) => {
                let methods = c.program.enum_methods.entry(key).or_default();
                for (m, pid) in inherited {
                    methods.entry(m).or_insert(pid);
                }
            }
            InheritSlot::Native(name) => {
                let methods = c.program.native_methods.entry(name).or_default();
                for (m, pid) in inherited {
                    methods.entry(m).or_insert(pid);
                }
            }
        }
    }
    c.program.field_ic_sites = c.field_ic_next;
    c.program.task_entry = c.spawn_entry_proto("<task entry>", None, 0, Span::RUNTIME);
    c.program.method_ic_sites = c.method_ic_next;
    c.program.range_key = crate::resolver::prelude_type_key(graph, crate::resolver::RANGE_STRUCT);
    c.program.recv_error_key =
        crate::resolver::prelude_type_key(graph, crate::resolver::RECV_ERROR_STRUCT);
    let try_send_error =
        crate::resolver::prelude_type_key(graph, crate::resolver::TRY_SEND_ERROR_ENUM);
    c.program.try_send_error_vids =
        ["Full", "Closed"].map(|v| c.variant_id_of_key(&try_send_error, v));
    c.program.location_key =
        crate::resolver::prelude_type_key(graph, crate::resolver::LOCATION_STRUCT);
    // Module 0 of a graph is the prelude.
    let prelude = graph.modules.first().map(|lm| &lm.ast.stmts[..]);
    c.program.print_defaults = call::prelude_print_defaults(prelude.unwrap_or_default())?;
    c.program.rebuild_struct_names(&c.field_widths);
    c.build_hooks();
    c.program.schema_types = c
        .listed_protocols
        .iter()
        .filter(|(_, listed)| crate::base::json_desc::lists_schema(listed))
        .map(|(key, _)| key.clone())
        .collect();
    c.build_provider_table()?;
    // The checker's bound lookup serves a protocol's defaults, so the runtime table must too. This
    // is the same map the compiler used to point a listing type's row at the shared proto; the
    // method table installs each one on the intrinsic rows its protocol grants.
    c.program.protocol_defaults = c
        .protocol_defaults
        .iter()
        .map(|((protocol, method), &proto)| (protocol.clone(), method.clone(), proto))
        .collect();
    let names = std::mem::take(&mut c.method_names);
    c.program.methods = crate::base::method_table::MethodTable::build(&c.program, names);
    Ok(c.program)
}

/// Compile a single in-memory module (test helper — no imports, treated as the entry).
/// Compile a program given as source text through the module graph, as `chezzi run` does: its
/// imports resolve against the checkout's `std` (test helper).
#[cfg(any(test, feature = "test-api"))]
pub fn compile_source(src: &str) -> Result<Program, CompileError> {
    // The entry's directory does not exist and is the root, so only `std` imports resolve: no file
    // another run left behind, and no `chezzi.toml` above it, can reach the program.
    let root = std::env::temp_dir().join(format!("chezzi-test-entry-{}", std::process::id()));
    let entry = root.join("main.chz");
    let graph = crate::resolver::build_graph_with_entry_source_and_root(
        &entry,
        Some(src.to_string()),
        Some(root),
    )
    .map_err(|e| CompileError {
        message: e.message,
        span: e.span,
    })?;
    compile_graph(&graph)
}

#[cfg(any(test, feature = "test-api"))]
pub fn compile_module_standalone(module: &Module) -> Result<Program, CompileError> {
    // Mirror the file-backed path: normalize named/default call arguments, then compile the
    // one-module graph (the prelude, then `module`) as `compile_graph` compiles any graph.
    let mut module = module.clone();
    crate::desugar::run_standalone(&mut module).map_err(|e| CompileError {
        message: e.message,
        span: e.span,
    })?;
    compile_graph(&crate::resolver::standalone_graph(&module.stmts))
}

/// A compiler-synthesized fn value, keyed by (item, the type args its body depends on)
/// (TICKET-226, generics design R4). A new synthesized fn kind adds an arm here and goes through
/// [`Compiler::synth_fn_proto`]; never a per-kind memo beside it.
#[derive(Clone, PartialEq, Eq, Hash)]
enum SynthFn {
    /// A bound's instance method read through a type parameter (`T.get`): one per (method, arity).
    ParamMethod { method: String, arity: usize },
    /// `json.decode[T]` read as a value (TICKET-214), keyed by the target's shape.
    Decode(crate::base::json_desc::TypeDescriptor<()>),
    /// The reader `json.decode` runs for the `Schema` type with this identity key.
    SchemaRead(String),
    /// A builtin type's static method read as a value (`List.from_iter`).
    NativeStatic(crate::base::builtin_method::NativeStatic),
}

/// The provider-table name of a `json.decode[T]` value proto. Unspellable (`$`), so no user decl
/// can collide with it.
fn decode_fn_name(pid: ProtoId) -> String {
    format!("$json.decode#{pid}")
}

/// A type whose own methods were compiled in Pass 2 and whose inherited protocol defaults join its
/// method map after the defaults are compiled.
enum InheritSlot {
    Struct(String),
    Enum(String),
    Native(String),
}

struct PendingInherit {
    slot: InheritSlot,
    /// The protocol keys the type lists, in declaration order.
    listed: Vec<String>,
}

struct Compiler {
    program: Program,
    /// TICKET-255 — the prelude types the graph records no use of ([`ModuleGraph::prelude_used`]):
    /// their prelude methods are not compiled, and [`Compiler::emit_new_struct`] stops a build that
    /// emits one.
    unused_prelude_types: Vec<&'static str>,
    /// Set per module from [`ModuleGraph::native_body_skips`]: the prelude's bodied
    /// native methods (`int.from`, `Option.unwrap`) that no source names get no proto.
    native_body_skips: crate::resolver::SkippedFns,
    /// TICKET-265 — set per module from [`ModuleGraph::fn_skips`]: the top-level fns of a std module
    /// that the program does not reach. They get no proto and their global slot stays unset.
    skip_fns: crate::resolver::SkippedFns,
    /// TICKET-250 — the checker's verdict per declared type, and the call sites it typed through a
    /// reserved protocol requirement. Consumed verbatim; the compiler decides no hook.
    hook_table: crate::checker::HookTable,
    hook_calls: crate::checker::HookCallTable,
    /// TICKET-262 — the checker's [`FieldWidthTable`]; read only by `rebuild_struct_names`.
    field_widths: crate::checker::FieldWidthTable,
    /// The protocol keys each declared type lists. See [`ListedProtocolTable`].
    listed_protocols: crate::checker::ListedProtocolTable,
    /// The own methods that override a protocol default, from the checker's decision.
    default_overrides: crate::checker::DefaultOverrideTable,
    /// The derived `hash`/`compare` bodies to synthesize, from the checker's decision.
    derived: crate::checker::DerivedTable,
    /// A bodied protocol default, compiled ONCE, keyed `(protocol runtime key, method name)`. Each
    /// listing type's method-table row points at this shared proto (no per-type bytecode copy).
    protocol_defaults: HashMap<(String, String), ProtoId>,
    /// Types whose own methods are compiled before the defaults; their inherited rows are applied
    /// after Pass 2.5 (a default body may need the module table a type pass does not yet have).
    pending_inheritance: Vec<PendingInherit>,
    /// Runtime type key → its hooks, gathered at each declaration and materialized into
    /// `Program::hooks_struct` / `hooks_enum` by [`Compiler::build_hooks`].
    hook_sets: HashMap<String, crate::base::hooks::HookSet>,
    /// Default-argument provider NAME → its dense `Op::MakeFuncIn` operand. Ids are handed out at
    /// EMIT sites (a call site in a module that cannot name the provider), which run before the
    /// declaring module is compiled — hence the indirection. See [`Compiler::build_provider_table`].
    provider_ids: HashMap<String, u32>,
    /// Default-argument provider NAME → `(its proto, the index of the module declaring it)`, filled
    /// as each declaring module is compiled. Materialized into `Program::providers` at the end.
    provider_defs: HashMap<String, (ProtoId, usize)>,
    /// A module-level `fn`'s `(declaring module, declared name) → proto id`, filled as each is
    /// reserved before its body compiles. Read only by the `Op::CallProto` lowering: a miss (a
    /// sibling declared later in the module, a module not compiled yet) stays `Op::Call`.
    fn_protos: HashMap<(usize, String), ProtoId>,
    /// The ONE memo of compiler-synthesized fn values (TICKET-226): one proto per [`SynthFn`], so
    /// two reads of the same item are one `Vm::fn_value`. See [`Compiler::synth_fn_proto`].
    synth_fns: HashMap<SynthFn, ProtoId>,
    /// M19 Phase 2b — the current module's global name → slot map, rebuilt at the start of each
    /// `compile_module`. Shared across the toplevel proto and every fn/method/closure compiled for
    /// the module, so a global reference anywhere in the module resolves to the same slot.
    globals: HashMap<String, u32>,
    /// The current module's globals in slot order (slot `i` ⇒ `global_slots[i]`), recorded into the
    /// module's [`ModuleProto`] so the run driver can pre-size storage + build its name→slot index.
    global_slots: Vec<String>,
    /// TICKET-183 — parallel to `global_slots`: the source line of the top-level let that created
    /// slot `i`, `0` when an import, fn, extern or native created it. Recorded into
    /// [`ModuleProto::let_lines`].
    global_let_lines: Vec<u32>,
    /// M19 Phase 4 — next struct-field inline-cache site id. Allocated densely across the WHOLE
    /// program (every module shares this `Compiler`), so each `GetField`/`SetField` on a struct
    /// field gets a unique slot into the VM's `field_ic` vector. Recorded into `Program::field_ic_sites`.
    field_ic_next: u32,
    /// M19 Phase 6 — next method-call inline-cache site id, allocated densely across the whole program
    /// (like `field_ic_next`). Each `CallMethod` op gets a unique slot into the VM's `method_ic`
    /// vector. Recorded into `Program::method_ic_sites`.
    method_ic_next: u32,
    /// The method names the call sites spell, one id each (`Program::methods` is built from them).
    method_names: crate::base::method_table::MethodNames,
    /// ROOT REDESIGN — module-scoped types: `(declaring module_idx, bare type name) → IDENTITY KEY`.
    /// The key is ALWAYS `<module-key>::<Name>` (no winner/loser, no bare keys) so every user
    /// struct/enum/variant/alias is unique by construction. Built once by
    /// [`Compiler::assign_type_keys`] before any module compiles. A name NOT in this map is a
    /// reserved/native type (`Result`/`Option`/`Match`/`Iterator`/FFI widths),
    /// which keeps its bare name (those never module-key).
    type_keys: HashMap<(usize, String), String>,
    /// The CURRENT module's bound module name → that module's index, rebuilt per `compile_module`
    /// (mirrors the checker's `imported_modules`). Lets `geo.Point(...)` resolve the qualified key.
    imported_modules: HashMap<String, usize>,
    /// The CURRENT module's index, set at the top of `compile_module` — the home module whose
    /// locally-declared types use its own `type_keys` entry.
    current_module_idx: usize,
    /// The opcode of each bodyless `native fn` a compiled module declares, keyed `(module idx, fn
    /// name)` ([`crate::base::op::native_decl_op`]; `std/json.chz`'s `_parse`). Filled in
    /// `hoist_types`, which runs over every module before any `compile_module`. A user module cannot
    /// declare a `native fn`, so no user fn is ever a key.
    native_ops: HashMap<(usize, String), Op>,
    /// FFI ROOT FIX (fix4): the checker-resolved C signature of every `extern` fn, keyed by `(graph
    /// module index, fn name)`. The extern lowering consumes THIS instead of re-resolving alias names
    /// itself — so every qualified/imported/aliased width resolves in its DEFINING module's scope
    /// (collision-proof). Filled once in `compile_graph` — the ONE extern-type resolver.
    extern_sigs: crate::checker::ExternTable,
    /// The checker's argument slot plan per bound call, keyed `(graph module index, call NodeId)`
    /// (see [`crate::checker::CallPlanTable`]). Filled in `compile_graph`/`compile_module_standalone`
    /// from `resolve_call_tables`; read only by [`Self::compile_plan_args`].
    call_plans: crate::checker::CallPlanTable,
    /// M24 — the checker-produced static-witness contract (see [`crate::checker::WitnessTable`]),
    /// consumed verbatim: `fns` drives the hidden trailing `$w:T` params a generic fn's proto gets,
    /// `calls` drives the extra argument each call site pushes.
    witnesses: crate::checker::WitnessTable,
    /// W7-43 — the checker's per-`?.`-carrier lowering decision (see
    /// [`crate::checker::CarrierTable`]), consumed verbatim: the backend is type-blind and cannot
    /// re-derive whether a carrier's operand was an `Option` or a `Result`.
    carriers: crate::checker::CarrierTable,
    /// Which `.sum()` sites need a `0.0` SEED pushed as a hidden argument. The backend is
    /// type-blind — an empty `List[float]` carries no element to read a kind off — so this is
    /// CONSUMED from the checker and never re-derived; a MISS means "plain numeric sum", which is the
    /// pre-fix lowering. See [`crate::checker::SumSeedTable`].
    sum_seeds: crate::checker::SumSeedTable,
    /// TICKET-180 — the checker's answer to what every name head means; the ONLY source for
    /// it. Read through [`Compiler::resolution`].
    resolutions: crate::checker::ResolutionTable,
    /// TICKET-184 — fns the checker proved cannot fall off their end; their fall-off traps.
    fall_off: crate::checker::FallOffTable,
    /// W8-21 — which implicit success-coercion (if any) each declared `T?`/`T!E` return sink applies
    /// to its bare success value, consumed verbatim: the backend is type-blind and cannot re-derive
    /// whether the returned expression is already a carrier. A MISS means `NoWrap` — the pre-fix
    /// lowering. See [`crate::checker::RetCoerceTable`].
    ret_coerce: crate::checker::RetCoerceTable,
    /// TICKET-227 -- the checker's implicit wraps, keyed by (module idx, NodeId). Applied only by
    /// [`Self::compile_expr`].
    wraps: crate::checker::WrapTable,
    /// TICKET-054 review fix — which call arguments must widen int→float AT THE CALL SITE (a
    /// M24 — the witness slot tags (`crate::checker::witness_tag`) the NEXT
    /// [`Self::compile_fn_body`] declares as trailing `$w:<tag>` params, in declaration order. DECLARATION only: a nested body's REACH is read off the
    /// frame it is emitting into ([`FnComp::witness_ref`]), never from here, so this cannot drift
    /// from what was actually captured.
    witness_locals: Vec<String>,
    /// M24 — the witness params for the NEXT `compile_fn_body`, set only at the module-level `fn`
    /// emit site (so a nested `fn` sharing a top-level fn's name can never inherit its arity).
    pending_witnesses: Vec<String>,
    /// String-interpolation fragment discriminators for the [`crate::checker::WitnessKey`] and
    /// [`crate::checker::CarrierKey`]: the
    /// whole-string span + the fragment's 0-based ordinal, maintained (save/restore) around each
    /// fragment in `compile_interp`. Mirrors the checker's `kw_frag_ctx`/`kw_frag_ord` so the keyword-call
    /// key computed at lookup matches the one the checker recorded. Inert (`Span::default()`/`0`)
    /// outside interpolation.
    kw_frag_ctx: crate::lexer::Span,
    kw_frag_ord: usize,
}

impl Compiler {
    /// The name method `m` of module `module_idx` is compiled and tabled under: a `from`
    /// overload's internal name (`from$int`) from the checker's
    /// [`crate::checker::WitnessTable::overload_names`], else its own name.
    fn method_name(&self, module_idx: usize, m: &FnDecl) -> String {
        self.witnesses
            .overload_names
            .get(&(module_idx, m.name_span))
            .cloned()
            .unwrap_or_else(|| m.name.clone())
    }

    /// The defaults a type inherits from the protocols its declaration lists, sorted by protocol
    /// then method, as `(method, shared proto)`: once under its name and once under the default's own
    /// name. A type's own method is inserted FIRST and wins.
    fn inherited_defaults_of(&self, listed: &[String]) -> Vec<(String, ProtoId)> {
        let mut out = Vec::new();
        for protocol in listed {
            let mut hits: Vec<(&String, ProtoId)> = self
                .protocol_defaults
                .iter()
                .filter(|((p, _), _)| p == protocol)
                .map(|((_, m), pid)| (m, *pid))
                .collect();
            hits.sort_by(|a, b| a.0.cmp(b.0));
            for (m, pid) in hits {
                out.push((m.clone(), pid));
                out.push((
                    crate::base::provider_name::protocol_default_provider(protocol, m),
                    pid,
                ));
            }
        }
        out
    }
}

/// A static-method witness value: the type's runtime key + the method name, joined by a control char
/// that can never appear in a type key or identifier (`Op::CallStaticDyn` splits it).
fn static_key(type_key: &str, method: &str) -> String {
    format!("{type_key}\u{1}{method}")
}

/// M19 lever #2 — register an enum variant into BOTH program tables, assigning it the next dense
/// `variant_id` (`variants_by_id.len()`, a global gap-free counter — the analogue of how `StructDef`
/// gets its `tid` from `structs.len()`). Keeps `variants` (`(enum, variant)`→def) and `variants_by_id`
/// (id→def) in lockstep so cold-path id→names resolution is O(1). The map is keyed by the
/// `(enum, variant)` pair, so two enums may share a variant name yet get distinct ids.
fn register_variant(program: &mut Program, enum_name: &str, variant: &str, arity: usize) {
    let variant_id = program.variants_by_id.len() as u32;
    let def = VariantDef {
        enum_name: enum_name.to_string(),
        name: variant.to_string(),
        arity,
        variant_id,
    };
    program.variants_by_id.push(def.clone());
    program
        .variants
        .insert((enum_name.to_string(), variant.to_string()), def);
}

impl Compiler {
    /// Materialize `Program::providers` from the emit-site ids and the declaration-site protos.
    /// Runs last, for the same reason [`Compiler::build_hooks`] does: the caller's module is
    /// compiled BEFORE the definer's, so a provider's `ProtoId` is only known once every module has
    /// been compiled.
    ///
    /// A mentioned provider with no compiled declaration is a hard `CompileError`, never a hole in
    /// the table. That is what makes the checker's side of this safe: it types an out-of-closure
    /// provider call from the parameter slot rather than resolving the definer's signature, so a
    /// desugar/compiler disagreement about which defaults get providers must surface as a build
    /// failure here rather than as a missing runtime symbol.
    fn build_provider_table(&mut self) -> Result<(), CompileError> {
        if self.provider_ids.is_empty() {
            return Ok(());
        }
        let mut table = vec![None; self.provider_ids.len()];
        for (name, &id) in &self.provider_ids {
            let Some(&def) = self.provider_defs.get(name) else {
                return Err(CompileError {
                    message: format!(
                        "internal: no provider function was compiled for {}",
                        crate::base::provider_name::display_fn_name(name)
                    ),
                    span: Span::RUNTIME,
                });
            };
            table[id as usize] = Some(def);
        }
        self.program.providers = table
            .into_iter()
            .map(|e| e.expect("every id was just filled"))
            .collect();
        Ok(())
    }

    /// The dense `Op::MakeFuncIn` operand for `name`, allocating one on first mention.
    fn provider_id(&mut self, name: &str) -> u32 {
        let next = self.provider_ids.len() as u32;
        *self.provider_ids.entry(name.to_string()).or_insert(next)
    }

    /// Materialize `Program::hooks_struct` (by `tid`) and `Program::hooks_enum` (by `variant_id`)
    /// from the checker's verdicts. Runs last: both id spaces are final only then.
    fn build_hooks(&mut self) {
        let mut by_tid = vec![0u32; self.program.struct_names.len()];
        for (key, def) in &self.program.structs {
            if let Some(set) = self.hook_sets.get(key) {
                by_tid[def.tid as usize] = set.0;
            }
        }
        let by_vid = self
            .program
            .variants_by_id
            .iter()
            .map(|vd| self.hook_sets.get(&vd.enum_name).map_or(0, |set| set.0))
            .collect();
        let eq = crate::base::hooks::Hook::Eq.bit();
        self.program.any_eq_hook = self.hook_sets.values().any(|set| set.0 & eq != 0);
        self.program.hooks_struct = by_tid;
        self.program.hooks_enum = by_vid;
    }

    fn new() -> Self {
        let mut program = Program {
            protos: Vec::new(),
            proto_home: Vec::new(),
            structs: HashMap::new(),
            range_key: crate::resolver::RANGE_STRUCT.to_string(),
            recv_error_key: crate::resolver::RECV_ERROR_STRUCT.to_string(),
            try_send_error_vids: [crate::base::op::VID_NONE; 2],
            location_key: crate::resolver::LOCATION_STRUCT.to_string(),
            print_defaults: [String::new(), String::new()],
            protocol_defaults: Vec::new(),
            enum_methods: HashMap::new(),
            enum_home: HashMap::new(),
            providers: Vec::new(),
            native_methods: HashMap::new(),
            native_home: HashMap::new(),
            variants: HashMap::new(),
            variants_by_id: Vec::new(),
            struct_names: Vec::new(),
            struct_widths: Vec::new(),
            any_eq_hook: false,
            hooks_struct: Vec::new(),
            hooks_enum: Vec::new(),
            schema_types: std::collections::HashSet::new(),
            modules: Vec::new(),
            field_ic_sites: 0,
            method_ic_sites: 0,
            methods: Default::default(),
            task_entry: 0,
            cffi_defs: Vec::new(),
            tests: Vec::new(),
            suites: Vec::new(),
            nested_tests: HashMap::new(),
        };
        // Built-in Result / Option variants, available without declaration. M19 lever #2 — these are
        // registered FIRST so they get the fixed dense ids `Ok`=VID_OK(0), `Err`=VID_ERR(1),
        // `Some`=VID_SOME(2), `None`=VID_NONE_VARIANT(3) that `?`/error-gating compare against (the
        // order of this array IS the id assignment; assert it matches the op.rs constants below).
        for (v, e, arity) in [
            ("Ok", "Result", 1),
            ("Err", "Result", 1),
            ("Some", "Option", 1),
            ("None", "Option", 0),
        ] {
            register_variant(&mut program, e, v, arity);
        }
        let vid =
            |p: &Program, e: &str, v: &str| p.variants[&(e.to_string(), v.to_string())].variant_id;
        debug_assert_eq!(vid(&program, "Result", "Ok"), crate::base::op::VID_OK);
        debug_assert_eq!(vid(&program, "Result", "Err"), crate::base::op::VID_ERR);
        debug_assert_eq!(vid(&program, "Option", "Some"), crate::base::op::VID_SOME);
        debug_assert_eq!(
            vid(&program, "Option", "None"),
            crate::base::op::VID_NONE_VARIANT
        );
        // M19 memory-layout lever #1 — register the native std structs a native fn builds (`Match`,
        // `FileInfo`): their decl-order field names, from their `native
        // struct` decls, resolve field reads + Display.
        for (name, fields) in crate::native::std_embed::NATIVE_STRUCT_LAYOUTS {
            let tid = program.structs.len() as u32;
            program.structs.insert(
                name.to_string(),
                StructDef {
                    fields: fields.iter().map(|f| f.to_string()).collect(),
                    fn_fields: Default::default(),
                    methods: HashMap::new(),
                    module_idx: 0,
                    tid,
                    test_methods: Vec::new(),
                    // Native std structs are not module-keyed; key == display name.
                    display_name: name.to_string(),
                },
            );
        }
        Compiler {
            program,
            unused_prelude_types: Vec::new(),
            native_body_skips: Default::default(),
            skip_fns: crate::resolver::SkippedFns::default(),
            hook_table: crate::checker::HookTable::new(),
            hook_calls: crate::checker::HookCallTable::new(),
            field_widths: crate::checker::FieldWidthTable::new(),
            listed_protocols: crate::checker::ListedProtocolTable::new(),
            default_overrides: crate::checker::DefaultOverrideTable::new(),
            derived: crate::checker::DerivedTable::new(),
            protocol_defaults: HashMap::new(),
            pending_inheritance: Vec::new(),
            hook_sets: HashMap::new(),
            globals: HashMap::new(),
            provider_ids: HashMap::new(),
            provider_defs: HashMap::new(),
            fn_protos: HashMap::new(),
            synth_fns: HashMap::new(),
            global_slots: Vec::new(),
            global_let_lines: Vec::new(),
            field_ic_next: 0,
            method_ic_next: 0,
            method_names: crate::base::method_table::MethodNames::with_std(),
            type_keys: HashMap::new(),
            imported_modules: HashMap::new(),
            current_module_idx: 0,
            native_ops: HashMap::new(),
            extern_sigs: crate::checker::ExternTable::new(),
            call_plans: crate::checker::CallPlanTable::new(),
            witnesses: crate::checker::WitnessTable::default(),
            carriers: crate::checker::CarrierTable::new(),
            sum_seeds: crate::checker::SumSeedTable::new(),
            resolutions: crate::checker::ResolutionTable::new(),
            fall_off: crate::checker::FallOffTable::new(),
            ret_coerce: crate::checker::RetCoerceTable::new(),
            wraps: crate::checker::WrapTable::new(),
            witness_locals: Vec::new(),
            pending_witnesses: Vec::new(),
            kw_frag_ctx: crate::lexer::Span::default(),
            kw_frag_ord: 0,
        }
    }

    /// ROOT REDESIGN — Pass 0: assign the canonical IDENTITY KEY to every module-scoped user type.
    /// Scans every (non-native) module's struct / enum / alias names and keys EACH one
    /// `<module-key>::<Name>` (via [`crate::resolver::module_keys`]) — no winner/loser, no bare keys,
    /// so every user type is unique by construction (a cross-module name clash is just two distinct
    /// keys). Reserved/native names are never user-declared here, so they keep their bare name (absent
    /// from this map).
    fn assign_type_keys(&mut self, graph: &ModuleGraph) {
        // A protocol has no runtime layout, but its key names the home of its compiled defaults
        // and must match the checker's resolved protocol keys (which are module-keyed).
        for k in crate::resolver::user_type_keys(graph) {
            self.type_keys.insert((k.module, k.name), k.key);
        }
    }

    /// The IDENTITY KEY for a type `name` declared in module `module_idx` (always `<module-key>::Name`
    /// for a user type). A name absent from the map is a reserved/native type — return it bare.
    fn type_key(&self, module_idx: usize, name: &str) -> String {
        self.type_keys
            .get(&(module_idx, name.to_string()))
            .cloned()
            .unwrap_or_else(|| name.to_string())
    }

    /// The id of the method name `name` (`Op::CallMethod`'s operand).
    fn method_id(&mut self, name: &str) -> crate::base::method_table::MethodId {
        self.method_names.intern(name)
    }

    /// M19 Phase 6 — allocate an inline-cache site id for a `CallMethod` op. Every method/module-member
    /// call gets a fresh dense id (the VM fills it only for struct-method dispatch; module/core-type
    /// calls leave it empty, costing one unused `method_ic` slot — negligible).
    fn next_method_ic(&mut self) -> u32 {
        let id = self.method_ic_next;
        self.method_ic_next += 1;
        id
    }

    /// M19 Phase 4 — allocate an inline-cache site id for a field op. Numeric field names are tuple
    /// element access (`t.0`/`t.1`; identifiers can never start with a digit), which dispatches to
    /// the tuple arm and never reads the IC — those get [`NO_IC`] and consume no slot. Every other
    /// (identifier) field op gets a fresh dense id.
    fn next_field_ic(&mut self, name: &str) -> u32 {
        if name.bytes().all(|b| b.is_ascii_digit()) {
            NO_IC
        } else {
            let id = self.field_ic_next;
            self.field_ic_next += 1;
            id
        }
    }

    /// M19 Phase 2b — resolve a module-global name to its compile-time slot. The checker rejects
    /// undefined names before compilation, so every name reaching a global load/store/define site is
    /// guaranteed to have been collected by [`Compiler::collect_globals`].
    fn global_slot(&self, name: &str) -> u32 {
        *self.globals.get(name).unwrap_or_else(|| {
            panic!("compiler: global '{name}' has no slot (checker should reject undefined names)")
        })
    }

    /// M19 Phase 2b — pre-scan a module's globals into `self.globals`/`self.global_slots` before any
    /// code is emitted, so forward references (a fn body reading a global declared later, an import
    /// used before its line) resolve to a stable slot. Order: imports, then top-level `fn`s, then
    /// top-level `let`s — only internal consistency matters (the run driver reads the same list).
    ///
    /// `native` is the module's native-std name (`Some("std.fs")`) — a HYBRID native module's
    /// `native fn`s are module globals too, see the `StmtKind::Native` arm below.
    fn collect_globals(&mut self, binds: &[(String, crate::resolver::GlobalSource)]) {
        use crate::resolver::GlobalSource;
        self.globals.clear();
        self.global_slots.clear();
        self.global_let_lines.clear();
        let add = |name: String, globals: &mut HashMap<String, u32>, slots: &mut Vec<String>| {
            if !globals.contains_key(&name) {
                globals.insert(name.clone(), slots.len() as u32);
                slots.push(name);
            }
        };
        // Every slot before the first `let` holds a hoisted value from the start: no let line.
        for (name, source) in binds.iter().cloned() {
            match source {
                GlobalSource::Import
                | GlobalSource::Native
                | GlobalSource::Extern
                | GlobalSource::Fn => {
                    add(name, &mut self.globals, &mut self.global_slots);
                }
                GlobalSource::Let { line } => {
                    // TICKET-183: only a slot this let CREATES starts uninitialized at its line.
                    if !self.globals.contains_key(&name) {
                        self.global_let_lines.resize(self.global_slots.len(), 0);
                        add(name, &mut self.globals, &mut self.global_slots);
                        self.global_let_lines.push(line);
                    }
                }
            }
        }
        self.global_let_lines.resize(self.global_slots.len(), 0);
        debug_assert_eq!(self.global_let_lines.len(), self.global_slots.len());
    }

    /// Pass 1: register struct / enum declarations into the program-global tables under their
    /// module-scoped RUNTIME KEY (bare in the no-collision case; `<dotted>::Name` on a real clash).
    fn hoist_types(&mut self, module_idx: usize, stmts: &[Stmt]) -> Result<(), CompileError> {
        for stmt in stmts {
            match &stmt.kind {
                StmtKind::Struct { name, fields, .. } => {
                    let key = self.type_key(module_idx, name);
                    if self.program.structs.contains_key(&key) {
                        return Err(CompileError {
                            message: format!("type '{name}' is already defined"),
                            span: stmt.span,
                        });
                    }
                    // M19 Phase 5b — a dense, declaration-order type id (the map only grows, dup names
                    // are rejected above, so the pre-insert count is a stable unique id per layout).
                    let tid = self.program.structs.len() as u32;
                    self.program.structs.insert(
                        key.clone(),
                        StructDef {
                            fields: fields.iter().map(|f| f.name.clone()).collect(),
                            fn_fields: fields
                                .iter()
                                .filter(|f| matches!(f.ty, Type::Func { .. }))
                                .map(|f| f.name.clone())
                                .collect(),
                            methods: HashMap::new(),
                            // ROOT REDESIGN — set the DECLARING module here (pass 1) so it is correct
                            // even for a struct with no methods (pass 2 only filled it inside the
                            // methods loop). `json.decode` field-type resolution relies on this.
                            module_idx,
                            tid,
                            test_methods: Vec::new(), // filled in pass 2
                            // ROOT REDESIGN — bare name for display; `key` is the identity it's keyed by.
                            display_name: name.clone(),
                        },
                    );
                }
                // Type-erased: type parameters are checker-only, the runtime is identical for
                // `Tree[int]` and `Tree[str]`.
                StmtKind::Enum { name, variants, .. } => {
                    // M19 lever #2 — assign each variant the next dense `variant_id` (user variants
                    // follow the fixed native ids at `4..`, in declaration order). The enum is keyed
                    // by its module-scoped runtime key (bare unless a cross-module clash).
                    let key = self.type_key(module_idx, name);
                    for v in variants {
                        register_variant(&mut self.program, &key, &v.name, v.payload.len());
                    }
                }
                // A bodyless `native fn` that names an engine operation: its bare calls lower to
                // the opcode. Runs in pass 1 (every module) before pass 2 compiles any bare call.
                StmtKind::Native(d) => {
                    if let Some(op) = crate::base::op::native_decl_op(&d.name) {
                        self.native_ops.insert((module_idx, d.name.clone()), op);
                    }
                }
                StmtKind::Let { .. }
                | StmtKind::Assign { .. }
                | StmtKind::Fn(_)
                | StmtKind::Protocol { .. }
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
                | StmtKind::Import(_)
                | StmtKind::Extern { .. }
                | StmtKind::NativeStruct { .. }
                | StmtKind::NativeEnum { .. }
                | StmtKind::NativeType { .. }
                | StmtKind::Assert { .. }
                | StmtKind::Expr(_) => {}
            }
        }
        Ok(())
    }

    /// Record a module's imported module bindings, so a qualified `geo.Point(...)` resolves to the
    /// right module's runtime key.
    fn bind_module_imports(&mut self, imports: &[ResolvedImport]) {
        self.imported_modules.clear();
        for imp in imports {
            match &imp.import {
                Import::Module { path, alias, .. } => {
                    let bind = alias
                        .clone()
                        .unwrap_or_else(|| path.last().cloned().unwrap_or_default());
                    if let Some(tidx) = self.program.module_index(&imp.target) {
                        self.imported_modules.insert(bind, tidx);
                    }
                }
                // The resolver never resolves a variant import, so none reaches here.
                Import::Variants { .. } => {}
                // A from-import's callee is answered by its recorded Resolution.
                Import::From { .. } => {}
            }
        }
    }

    /// Pass 2.5: compile each bodied protocol DEFAULT once, under the protocol's runtime key. A
    /// listing type's method table points at this shared proto, so a default is never copied per
    /// type. This runs after `program.modules` holds every module's globals (a default body may
    /// read `json.decode`'s `parse` slot), and before the inherited rows are applied.
    fn compile_module_defaults(
        &mut self,
        module_idx: usize,
        lm: &crate::resolver::LoadedModule,
        binds: &[(String, crate::resolver::GlobalSource)],
        is_entry: bool,
        reached: Option<&HashSet<String>>,
    ) -> Result<(), CompileError> {
        self.collect_globals(binds);
        self.current_module_idx = module_idx;
        self.bind_module_imports(&lm.imports);
        // A std protocol default is compiled only when a source spells it after a `.`. The entry
        // module (a std file run or checked as one) and a source-less test graph keep every default.
        let keep = if lm.is_std() && !is_entry {
            reached
        } else {
            None
        };
        for stmt in &lm.ast.stmts {
            let StmtKind::Protocol { name, methods, .. } = &stmt.kind else {
                continue;
            };
            let key = self.type_key(module_idx, name);
            for m in methods {
                let Some(body) = &m.body else {
                    continue;
                };
                // An unreached std default: no source spells `.<name>`, so no call can run it.
                if !crate::resolver::keeps_default(keep, &m.name) {
                    continue;
                }
                let decl = FnDecl {
                    name: format!("{name}.{}", m.name),
                    attrs: Vec::new(),
                    name_span: m.name_span,
                    type_params: Vec::new(),
                    where_bounds: Vec::new(),
                    params: m.params.clone(),
                    ret: m.ret.clone(),
                    body: body.clone(),
                    body_source: None,
                    is_generator: m.is_generator,
                    is_test: false,
                    inline_expr_body: m.inline_expr_body,
                    doc: None,
                };
                let pid = self.compile_fn(&decl, false)?;
                self.protocol_defaults
                    .insert((key.clone(), m.name.clone()), pid);
            }
        }
        Ok(())
    }

    /// Pass 2: compile one module to a toplevel proto; record method protos into the type table.
    fn compile_module(
        &mut self,
        module_idx: usize,
        module: &Module,
        imports: &[ResolvedImport],
        is_entry: bool,
        binds: &[(String, crate::resolver::GlobalSource)],
    ) -> Result<ProtoId, CompileError> {
        // M19 Phase 2b: assign a stable slot to every module global before emitting any code, so
        // forward references (method/fn bodies, imports used before their line) resolve to a slot.
        self.collect_globals(binds);
        // Module-scoped types: record this module's index + its imported module bindings, so a
        // qualified `geo.Point(...)` resolves to the right module's runtime key.
        self.current_module_idx = module_idx;
        self.bind_module_imports(imports);
        // Compile struct methods first, recording their proto ids + this module as their home.
        for stmt in &module.stmts {
            if let StmtKind::Struct {
                name,
                methods,
                fields,
                ..
            } = &stmt.kind
            {
                let key = self.type_key(module_idx, name);
                // The struct's `[T]`s are in scope for every method body + field default below (they
                // shadow a same-named module `type T = float` alias at each coercion site).
                let mut test_methods: Vec<String> = Vec::new();
                let mut suite_tests: Vec<(String, ProtoId)> = Vec::new();
                let mut hooks: HashMap<String, ProtoId> = HashMap::new();
                if let Some(set) = self.hook_table.get(&(module_idx, key.clone())) {
                    self.hook_sets.insert(key.clone(), *set);
                }
                // TICKET-255 — a prelude struct's methods are compiled only for a graph that uses it.
                let skip = module_idx == 0 && self.unused_prelude_types.contains(&name.as_str());
                for m in methods.iter().filter(|_| !skip) {
                    let mname = self.method_name(module_idx, m);
                    self.pending_witnesses = self.member_witnesses(module_idx, &key, &mname);
                    let pid = self.compile_fn(m, false)?;
                    let def = self.program.structs.get_mut(&key).expect("hoisted");
                    def.module_idx = module_idx;
                    def.methods.insert(mname, pid);
                    if m.is_test {
                        test_methods.push(m.name.clone());
                        suite_tests.push((m.name.clone(), pid));
                    } else if LIFECYCLE_HOOKS.contains(&m.name.as_str()) {
                        hooks.insert(m.name.clone(), pid);
                    }
                }
                // Its inherited defaults join the row after Pass 2.5, when they are compiled.
                let listed = self.listed_protocols.get(&key).cloned().unwrap_or_default();
                // The field-wise methods the checker decided (never one the user wrote).
                let field_names: Vec<String> = fields.iter().map(|f| f.name.clone()).collect();
                for method in self.derived.get(&key).cloned().unwrap_or_default() {
                    let decl = derive::synthesize(method, &field_names)?;
                    let mname = self.method_name(module_idx, &decl);
                    self.pending_witnesses = Vec::new();
                    let pid = self.compile_fn(&decl, false)?;
                    let def = self.program.structs.get_mut(&key).expect("hoisted");
                    def.methods.insert(mname, pid);
                }
                if !listed.is_empty() {
                    self.pending_inheritance.push(PendingInherit {
                        slot: InheritSlot::Struct(key.clone()),
                        listed,
                    });
                }
                if !test_methods.is_empty() {
                    let def = self.program.structs.get_mut(&key).expect("hoisted");
                    def.test_methods = test_methods;
                    // A struct with ≥1 `test fn` method is a suite. Emit a zero-arg constructor thunk
                    // (returns `Suite(<each field default>)`) so the runner builds the instance via
                    // `run_proto`, then record discovery metadata — entry module only.
                    if is_entry {
                        let new_thunk = self.compile_suite_new_thunk(name, fields, stmt.span)?;
                        // Only retain hooks that are actually lifecycle methods (already filtered above).
                        self.program.suites.push(SuiteInfo {
                            name: name.clone(),
                            new_thunk,
                            tests: suite_tests,
                            hooks,
                        });
                    }
                }
            }
        }
        // Compile enum methods next (type-erased — no `StructDef`/`tid`), recording proto ids under
        // the enum's module-scoped runtime key. Mirrors the struct-method pass above.
        for stmt in &module.stmts {
            if let StmtKind::Enum { name, methods, .. } = &stmt.kind {
                let key = self.type_key(module_idx, name);
                // An enum with no own method may still inherit a default, so only a type with
                // neither is skipped.
                let listed = self.listed_protocols.get(&key).cloned().unwrap_or_default();
                if methods.is_empty() && listed.is_empty() {
                    continue;
                }
                // As for a prelude struct: compiled only for a graph that uses it.
                let skip = module_idx == 0 && self.unused_prelude_types.contains(&name.as_str());
                let mut compiled: HashMap<String, ProtoId> = HashMap::new();
                if let Some(set) = self.hook_table.get(&(module_idx, key.clone())) {
                    self.hook_sets.insert(key.clone(), *set);
                }
                for m in methods.iter().filter(|_| !skip) {
                    let mname = self.method_name(module_idx, m);
                    self.pending_witnesses = self.member_witnesses(module_idx, &key, &mname);
                    let pid = self.compile_fn(m, false)?;
                    compiled.insert(mname, pid);
                }
                if !listed.is_empty() {
                    self.pending_inheritance.push(PendingInherit {
                        slot: InheritSlot::Enum(key.clone()),
                        listed,
                    });
                }
                self.program
                    .enum_methods
                    .entry(key.clone())
                    .or_default()
                    .extend(compiled);
                self.program.enum_home.insert(key, module_idx);
            }
        }
        // Compile native-struct BODIED methods (`fn stdout(self) -> …: <body>` on a `native struct`),
        // keyed by the reserved handle's BARE name (`"str"`) — reserved handle names are unique and
        // import-gated, so there is no user-type collision, and it matches the checker's bare re-seed of
        // the method table. Like the enum-method pass: type-erased (no `StructDef`/`tid`), routed via
        // `Program::native_methods` at the handle's `do_method_call` arm. The bodyless `native fn` sigs
        // compile NOTHING (their dispatch stays native).
        for stmt in &module.stmts {
            if let StmtKind::NativeStruct {
                name,
                protocols,
                bodied_methods,
                ..
            } = &stmt.kind
            {
                let listed: Vec<String> = protocols.iter().map(|p| p.bound.name.clone()).collect();
                if bodied_methods.is_empty() && listed.is_empty() {
                    continue;
                }
                let mut compiled: HashMap<String, ProtoId> = HashMap::new();
                // A skipped prelude native-struct body still records its inherited defaults: those
                // point at the protocol's shared proto, not at a prelude body.
                for m in bodied_methods {
                    if self.native_body_skips.skips(&m.name) {
                        continue;
                    }
                    let pid = self.compile_fn(m, false)?;
                    // A bodied method wins over an inherited default of the same name.
                    compiled.insert(m.name.clone(), pid);
                }
                if !compiled.is_empty() {
                    self.program
                        .native_methods
                        .entry(name.clone())
                        .or_default()
                        .extend(compiled);
                }
                if !listed.is_empty() || self.program.native_methods.contains_key(name) {
                    self.program.native_home.insert(name.clone(), module_idx);
                }
                if !listed.is_empty() {
                    self.pending_inheritance.push(PendingInherit {
                        slot: InheritSlot::Native(name.clone()),
                        listed,
                    });
                }
            }
        }
        // A `native enum`'s bodied methods (`Option.unwrap`) join the ordinary enum-method table under
        // the enum's bare name, the key its variants are registered with.
        for stmt in &module.stmts {
            if let StmtKind::NativeEnum {
                name,
                bodied_methods,
                ..
            } = &stmt.kind
                && !bodied_methods.is_empty()
            {
                for m in bodied_methods {
                    if self.native_body_skips.skips(&m.name) {
                        continue;
                    }
                    let pid = self.compile_fn(m, false)?;
                    self.program
                        .enum_methods
                        .entry(name.clone())
                        .or_default()
                        .insert(m.name.clone(), pid);
                }
                self.program.enum_home.insert(name.clone(), module_idx);
            }
        }
        // The synthetic toplevel function: top-level `fn`s are hoisted as globals before the body.
        let mut fc = FnComp::new("<toplevel>".to_string(), 0, true);
        // Uniform by-reference capture: the module top level is a real frame too. A top-level
        // `for`-loop variable (or a block-local inside a top-level `if`/`for`/`while`) captured by a
        // nested fn / closure must box into a cell — otherwise the captured raw value hits
        // `CellLoad on a non-handle value` at runtime (check-OK / host-panic). Its
        // boxed-name set is computed exactly like every other fn body (`compile_fn_captured`). Names
        // that resolve as GLOBALS here (top-level `let`s / hoisted fns) are never `add_local`'d, so
        // `is_boxed_slot` never fires for them — only genuine frame locals (loop vars, block-lets) box.
        fc.boxed_names = captured_names_of_body(&module.stmts, &[]);
        for stmt in &module.stmts {
            if let StmtKind::Fn(decl) = &stmt.kind
                && !self.skip_fns.skips(&decl.name)
            {
                // M24: a module-level generic fn whose bound carries a static protocol requirement
                // gets hidden trailing witness params — the checker's `fns` table is the ONLY source.
                self.pending_witnesses = self
                    .witnesses
                    .fns
                    .get(&(module_idx, decl.name.clone()))
                    .cloned()
                    .unwrap_or_default();
                let pid = self.compile_module_fn(decl)?;
                // A hidden default-argument provider is reachable from a module that cannot name it
                // (`Op::MakeFuncIn`); record where it lives so `build_provider_table` can resolve it.
                if decl
                    .name
                    .starts_with(crate::base::provider_name::PROVIDER_PREFIX)
                {
                    self.provider_defs
                        .insert(decl.name.clone(), (pid, module_idx));
                }
                fc.emit(Op::MakeFunc(pid), stmt.span);
                let fn_slot = self.global_slot(&decl.name);
                fc.emit(Op::DefineGlobalSlot(fn_slot), stmt.span);
                // `chezzi test` discovery — a free `test fn` (entry module only).
                if decl.is_test && is_entry {
                    let name = crate::ast::test_block_name(&decl.name).unwrap_or(&decl.name);
                    self.program.tests.push((name.to_string(), pid));
                }
            }
            // extern C fns: register a CffiDef and bind the name to a `Cffi` value at module init,
            // exactly like a top-level `fn`. SINGLE-RESOLVER (fix5): each param/return CType comes
            // VERBATIM from the CHECKER-RESOLVED `extern_sigs` table — the ONLY extern-type resolver
            // (`compile_graph` fills it via `resolve_compile_tables`). The backend does ZERO alias/qualified/struct
            // resolution of its own, so a second resolver cannot exist or drift.
            if let StmtKind::Extern { lib, fns } = &stmt.kind {
                for ef in fns {
                    let sig = self
                        .extern_sigs
                        .get(&(self.current_module_idx, ef.name.clone()));
                    let params: Vec<CType> = ef
                        .params
                        .iter()
                        .enumerate()
                        .map(|(i, p)| {
                            // The checker is the real marshallability gate; this `ok_or_else` is a
                            // never-panic backstop (a user program must never abort the VM) for any
                            // path that bypasses it — it does not fire for valid programs.
                            sig.and_then(|s| s.params.get(i).cloned().flatten())
                                .ok_or_else(|| CompileError {
                                    message: format!(
                                        "type '{}' is not C-marshallable in extern fn '{}' \
                                         (v1 supports only int, float, bool, str, ptr, and a \
                                         struct of those)",
                                        ffi_type_display(p.ty.as_ref()),
                                        ef.name
                                    ),
                                    span: stmt.span,
                                })
                        })
                        .collect::<Result<_, _>>()?;
                    // `None` ⇒ void: either no annotation, or an annotation resolving to `nil`
                    // (incl. an alias to `nil`). The checker guarantees a non-void return is a scalar.
                    let ret = sig.and_then(|s| s.ret.clone());
                    let id = self.program.cffi_defs.len() as u32;
                    self.program.cffi_defs.push(CffiDef {
                        lib: lib.clone(),
                        name: ef.name.clone(),
                        params,
                        ret,
                        c_variadic: sig.is_some_and(|s| s.c_variadic),
                    });
                    fc.emit(Op::MakeCffi(id), stmt.span);
                    fc.emit(Op::DefineGlobalSlot(self.global_slot(&ef.name)), stmt.span);
                }
            }
        }
        self.compile_block_flat(&mut fc, &module.stmts)?;
        fc.emit(Op::Nil, Span::RUNTIME);
        fc.emit(Op::Return, Span::RUNTIME);
        Ok(self.finish(fc))
    }

    /// TICKET-255 — the one emit of `Op::NewStruct`. A prelude struct built in a graph that recorded no
    /// use of it stops the build: the skipped methods would otherwise fault at run time with a missing
    /// method.
    fn emit_new_struct(
        &self,
        fc: &mut FnComp,
        key: String,
        argc: usize,
        span: Span,
    ) -> Result<(), CompileError> {
        if let Some(name) = self
            .unused_prelude_types
            .iter()
            .find(|n| key == self.type_key(0, n))
        {
            return Err(CompileError {
                message: format!(
                    "internal error: this program builds a {name}, and ModuleGraph::prelude_used recorded none"
                ),
                span,
            });
        }
        fc.emit(Op::NewStruct(key, argc), span);
        Ok(())
    }

    /// Emit a synthetic zero-arg constructor thunk for a test suite: `return Suite(<field defaults>)`.
    /// Reuses the ordinary struct-construction op (`NewStruct`) over each field's already-desugared
    /// default expr, so the runner can build the instance via `run_proto` without Rust knowing the
    /// field values. Every suite field must carry a default (a zero-arg suite cannot be built otherwise).
    fn compile_suite_new_thunk(
        &mut self,
        name: &str,
        fields: &[crate::ast::Field],
        span: Span,
    ) -> Result<ProtoId, CompileError> {
        let mut fc = FnComp::new(crate::ast::private_name(&format!("new_{name}")), 0, false);
        for f in fields {
            match &f.default {
                Some(d) => {
                    self.compile_expr(&mut fc, d)?;
                }
                None => {
                    return Err(CompileError {
                        message: format!(
                            "test suite '{name}' field '{}' must have a default value (suites are constructed with no arguments)",
                            f.name
                        ),
                        span,
                    });
                }
            }
        }
        // ROOT REDESIGN — construct under the suite struct's IDENTITY KEY (always qualified), not its
        // bare name; the struct table is keyed by the qualified key. Suites are entry-module only.
        let key = self.type_key(self.current_module_idx, name);
        self.emit_new_struct(&mut fc, key, fields.len(), span)?;
        fc.emit(Op::Return, span);
        Ok(self.finish(fc))
    }
}

/// Build a synthesized `obj.method(args)` expression-statement (used to desugar comprehension
/// accumulation into a method call the existing codegen already handles).
fn method_call_stmt(obj: Expr, method: &str, args: Vec<Expr>, span: Span) -> Stmt {
    let callee = Expr {
        id: crate::ast::NodeId::SYNTH,
        kind: ExprKind::Field {
            obj: Box::new(obj),
            name: method.to_string(),
            name_span: span,
        },
        span,
    };
    Stmt {
        kind: StmtKind::Expr(Expr {
            id: crate::ast::NodeId::SYNTH,
            kind: ExprKind::Call {
                callee: Box::new(callee),
                args,
                named: Vec::new(),
                type_args: Vec::new(),
                bracket: None,
            },
            span,
        }),
        span,
    }
}

/// The `AssertCmp` an `assert`'s top-level condition renders, if it is a comparison. `In` is
/// excluded — its right operand is a whole collection, so rendering it would turn a one-line fault
/// into an unbounded dump — and `And`/`Or` never reach `binary_op` at all (short-circuit path).
fn assert_cmp(op: BinaryOp) -> Option<AssertCmp> {
    match op {
        BinaryOp::Lt => Some(AssertCmp::Lt),
        BinaryOp::LtEq => Some(AssertCmp::LtEq),
        BinaryOp::Gt => Some(AssertCmp::Gt),
        BinaryOp::GtEq => Some(AssertCmp::GtEq),
        BinaryOp::Eq => Some(AssertCmp::Eq),
        BinaryOp::NotEq => Some(AssertCmp::NotEq),
        BinaryOp::Add
        | BinaryOp::Sub
        | BinaryOp::Mul
        | BinaryOp::Div
        | BinaryOp::Mod
        | BinaryOp::And
        | BinaryOp::Or
        | BinaryOp::BitAnd
        | BinaryOp::BitOr
        | BinaryOp::BitXor
        | BinaryOp::Shl
        | BinaryOp::Shr
        | BinaryOp::In => None,
    }
}

fn binary_op(op: BinaryOp) -> Op {
    match op {
        BinaryOp::Add => Op::Add,
        BinaryOp::Sub => Op::Sub,
        BinaryOp::Mul => Op::Mul,
        BinaryOp::Div => Op::Div,
        BinaryOp::Mod => Op::Mod,
        BinaryOp::Lt => Op::Lt,
        BinaryOp::LtEq => Op::LtEq,
        BinaryOp::Gt => Op::Gt,
        BinaryOp::GtEq => Op::GtEq,
        BinaryOp::Eq => Op::Eq,
        BinaryOp::NotEq => Op::NotEq,
        BinaryOp::BitAnd => Op::BitAnd,
        BinaryOp::BitOr => Op::BitOr,
        BinaryOp::BitXor => Op::BitXor,
        BinaryOp::Shl => Op::Shl,
        BinaryOp::Shr => Op::Shr,
        BinaryOp::In => Op::Contains,
        BinaryOp::And | BinaryOp::Or => unreachable!("and/or handled by short-circuit path"),
    }
}

// ===== match lowering helpers =====

/// A `match` arm uniform over the statement form (`MatchArm`) and expression form (`MatchExprArm`),
/// so `compile_match_lit` can drive both.
trait MatchArmLike {
    type Body;
    fn pattern(&self) -> &Pattern;
    fn guard(&self) -> Option<&Expr>;
    fn body(&self) -> &Self::Body;
}

impl MatchArmLike for MatchArm {
    type Body = Block;
    fn pattern(&self) -> &Pattern {
        &self.pattern
    }
    fn guard(&self) -> Option<&Expr> {
        self.guard.as_ref()
    }
    fn body(&self) -> &Block {
        &self.body
    }
}

impl MatchArmLike for MatchExprArm {
    type Body = Expr;
    fn pattern(&self) -> &Pattern {
        &self.pattern
    }
    fn guard(&self) -> Option<&Expr> {
        self.guard.as_ref()
    }
    fn body(&self) -> &Expr {
        &self.body
    }
}

/// Emit a half-open range test `start <= scrut < end`: two comparisons, each jumping to the next
/// arm on failure (jumps pushed onto `fails`). Reuses `GtEq`/`Lt` + `JumpIfFalse` (no new opcode).
fn emit_range_test(
    fc: &mut FnComp,
    scrut: usize,
    (start, end, inclusive): (i64, i64, bool),
    fails: &mut Vec<usize>,
    span: Span,
) {
    // scrut >= start
    fc.emit_hidden_get(scrut, span);
    fc.emit(Op::ConstInt(start), span);
    fc.emit(Op::GtEq, span);
    fails.push(fc.emit_jump(Op::JumpIfFalse(0), span));
    // scrut < end (scrut <= end for `a..=b`)
    fc.emit_hidden_get(scrut, span);
    fc.emit(Op::ConstInt(end), span);
    fc.emit(if inclusive { Op::LtEq } else { Op::Lt }, span);
    fails.push(fc.emit_jump(Op::JumpIfFalse(0), span));
}

/// Emit the constant op that pushes a literal pattern's value (mirrors `compile_expr`'s literal
/// lowering; a pattern's string is plain — never interpolated).
fn emit_lit_const(fc: &mut FnComp, lit: &LitPattern, span: Span) {
    match lit {
        LitPattern::Int(n) => fc.emit(Op::ConstInt(*n), span),
        LitPattern::Float(f) => fc.emit(Op::ConstFloat(*f), span),
        LitPattern::Str(s) => fc.emit(Op::ConstStr(s.clone()), span),
        LitPattern::Bool(b) => fc.emit(if *b { Op::True } else { Op::False }, span),
    }
}

// ===== per-function compile state =====

struct LocalVar {
    name: String,
    depth: usize,
}

/// Compile-time state for one function (or the module toplevel): its code buffer, parallel spans,
/// local-slot allocation, and (for closures) the set of captured names.
/// Pending jumps for the innermost loop being compiled. `break` jumps land at the loop exit;
/// `continue` jumps land at the loop's increment/condition. Both targets are unknown when the
/// jump is emitted, so we collect placeholder `Op::Jump(0)` indices and patch them once the
/// targets are known (see `compile_while` / `compile_for`).
/// Where `emit_pattern` puts a name it binds. `Match` reads the checker's resolution (a refutable
/// pattern: a bare name may be a nullary variant) and declares a fresh local. The binding targets
/// never test: `Decl` is a `:=` (a module global at global scope, else a fresh local) and `Loop`
/// writes a `for` loop's raw slots in binder order.
enum BindInto<'a> {
    Match,
    Decl,
    Loop(std::slice::Iter<'a, usize>),
}

struct LoopCtx {
    continue_jumps: Vec<usize>,
    break_jumps: Vec<usize>,
    /// Number of open defer scopes enclosing this loop (captured at loop entry, before the body's
    /// own defer scope). A `break`/`continue` drains every defer scope from the break point down to
    /// (and including) the loop-body scope — i.e. `fc.defer_scopes - defer_floor` of them.
    defer_floor: usize,
    /// TASK B — number of open `parallel` nursery scopes enclosing this loop (captured at loop entry).
    /// A `break`/`continue` inside the loop body leaves every `parallel` scope opened within it before
    /// the matching `JoinNursery` runs; the compiler emits one `ReclaimNursery` per such escaped scope
    /// (`fc.nursery_scopes - nursery_floor`), mirroring the `LeaveDeferScope` drain for defers.
    nursery_floor: usize,
}

/// Render an extern param/return source `Type` for a marshallability error message (the surface
/// spelling the user wrote, e.g. `cdefs.DivT`). Used only by the never-panic backstop, so it covers
/// the spellings that reach an extern boundary; anything else falls back to a plain placeholder.
fn ffi_type_display(ty: Option<&Type>) -> String {
    match ty {
        Some(Type::Named { name: n, .. }) => n.clone(),
        Some(Type::Qualified { module, name, .. }) => format!("{module}.{name}"),
        Some(Type::Generic(n, ..)) => crate::ast::unprivate(n).to_string(),
        Some(_) => "<unsupported>".to_string(),
        None => crate::lexer::UNIT.to_string(),
    }
}
