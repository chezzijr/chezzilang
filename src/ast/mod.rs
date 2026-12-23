//! Abstract syntax tree (M2): the typed node shapes the parser produces from the lexer's
//! `Tok` stream. `Stmt` and `Expr` carry a `Span` (from the lexer) so later phases — and
//! parse errors — can point at exact source locations. Declarations (`FnDecl`, `Field`, …)
//! live inside the statement that owns them and inherit its span.
//!
//! Everything derives `Debug` so `chezzi ast` can pretty-print a tree with `{:#?}`.

pub use crate::lexer::Span;

mod carrier_temp;
pub mod codec;
pub mod consteval;
mod expr_kind;
mod names;
mod protocol;
mod visit;

pub use expr_kind::{
    BinaryOp, CompClause, CompKind, MatchExprArm, OptCall, TypeApplication, UnaryOp,
    type_application,
};

pub use carrier_temp::CarrierTemp;
pub use names::{
    bound_text, dotted_path, is_carrier_enum, is_private_name, private_name, type_param_text,
    type_source, unprivate,
};
pub use protocol::{Bound, ListedProtocol, MethodSig};
pub use visit::{
    Binder, Visitor, visit_exprs, visit_exprs_in_block, visit_exprs_in_block_all, walk_block,
    walk_type,
};

/// A whole parsed source file: a flat sequence of top-level statements.
#[derive(Debug, Clone, PartialEq, borsh::BorshSerialize, borsh::BorshDeserialize)]
pub struct Module {
    pub stmts: Vec<Stmt>,
    /// Module-header doc-comment: the contiguous run of `#` comment lines starting at line 1
    /// (blank/non-comment line detaches; one leading `# ` stripped per line). Runtime-inert;
    /// surfaced by generated docs.
    pub doc: Option<String>,
}

/// A block is just a list of statements (a function body, an `if` arm, a loop body, …).
pub type Block = Vec<Stmt>;

/// W12-21 / TICKET-109 — the deepest bracket nesting `chezzi ast` prints in the pretty `{:#?}` form.
/// `{:#?}` indents every line by its depth, so a left-nested chain of n nodes renders O(n²) bytes (a
/// 500-term `and` chain: 20 MB in 24 s). Past this depth [`write_dump`] prints the one-line `{:?}`
/// form instead. The deepest tracked `.chz` file renders 48 levels deep.
pub const AST_DUMP_MAX_PRETTY_DEPTH: usize = 128;

/// The deepest bracket nesting of `module`'s compact `{:?}` rendering. A sink that stores nothing
/// counts it, so the probe costs O(n) time and no memory. Brackets inside a string literal do not
/// count.
pub fn debug_nesting(module: &Module) -> usize {
    struct Probe {
        depth: usize,
        max: usize,
        in_str: bool,
        esc: bool,
    }
    impl std::fmt::Write for Probe {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            for b in s.bytes() {
                if self.in_str {
                    if self.esc {
                        self.esc = false;
                    } else if b == b'\\' {
                        self.esc = true;
                    } else if b == b'"' {
                        self.in_str = false;
                    }
                    continue;
                }
                match b {
                    b'"' => self.in_str = true,
                    b'(' | b'[' | b'{' => {
                        self.depth += 1;
                        self.max = self.max.max(self.depth);
                    }
                    b')' | b']' | b'}' => self.depth = self.depth.saturating_sub(1),
                    _ => {}
                }
            }
            Ok(())
        }
    }
    let mut probe = Probe {
        depth: 0,
        max: 0,
        in_str: false,
        esc: false,
    };
    // `Probe::write_str` never fails, and a derived `Debug` impl fails only when its sink does.
    let _ = std::fmt::write(&mut probe, format_args!("{module:?}"));
    probe.max
}

/// Write `chezzi ast`'s dump of `module` to `out`, newline-terminated: `{:#?}` when
/// [`debug_nesting`] is at most [`AST_DUMP_MAX_PRETTY_DEPTH`], else the one-line `{:?}`. Both forms
/// stream straight into `out` (DEC-091: never build the render as a `String` first).
pub fn write_dump(out: &mut impl std::io::Write, module: &Module) -> std::io::Result<()> {
    if debug_nesting(module) <= AST_DUMP_MAX_PRETTY_DEPTH {
        writeln!(out, "{module:#?}")
    } else {
        writeln!(out, "{module:?}")
    }
}

// ===== statements =====

#[derive(Debug, Clone, PartialEq, borsh::BorshSerialize, borsh::BorshDeserialize)]
pub struct Stmt {
    pub kind: StmtKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, borsh::BorshSerialize, borsh::BorshDeserialize)]
pub enum StmtKind {
    /// `x := expr` (ty = None) or `name: Type = expr` (ty = Some). `target` holds one `Ident` for a
    /// plain/typed let, or a `Tuple` of `Ident`/`Wildcard`/`Tuple` for a destructuring let
    /// (`a, (b, c) := pair()`); a destructuring let always has `ty = None`. Each `Ident` carries its
    /// binding-NAME span (diagnostic-only: the LSP records a decl-site hover; `Span::default()` for
    /// synthesized lets, which never collide with a real hover position).
    Let {
        target: Pattern,
        ty: Option<Type>,
        value: Expr,
        /// True for a `const T` binding (`PI: const int = 3`) — an immutable binding: the checker
        /// rejects any later reassignment of the name. Only ever set on a single-name typed let
        /// (the parser rejects `const` on params/`:=`/destructuring).
        /// Compile-time-only, like a rejected reassignment: never read by desugar/compiler or either
        /// engine (`const` freezes the NAME; the object it points at stays mutable — shallow).
        is_const: bool,
        /// Doc-comment: the contiguous run of `#` comment lines immediately above this `let`
        /// (blank line detaches). Purely informational (surfaced on LSP hover for top-level lets);
        /// runtime-inert — never read by desugar/compiler/checker codegen or either engine.
        doc: Option<String>,
    },
    /// `target op value`, e.g. `count += 1`, `x = 3`.
    Assign {
        target: Expr,
        op: AssignOp,
        value: Expr,
    },
    /// A top-level or method function definition.
    Fn(FnDecl),
    /// `struct Name:` (or `struct Name[A, B]:`) with fields and (optionally) methods.
    Struct {
        name: String,
        /// Source span of the declared-NAME token (`P` in `struct P:`). Diagnostic-only (the LSP
        /// records a decl-site hover at the type name); runtime-inert, like `Field.name_span` /
        /// `Param.name_span`. `Span::default()` for any synthesized decl.
        name_span: Span,
        type_params: Vec<TypeParam>,
        /// The protocol list after the name and type params (`struct Sq(Shape):`), maybe empty.
        protocols: Vec<ListedProtocol>,
        fields: Vec<Field>,
        methods: Vec<FnDecl>,
        /// Doc-comment (see `Let::doc`). Runtime-inert; surfaced on hover for the struct name.
        doc: Option<String>,
        /// Attributes on the line(s) above the declaration (`@rename_all("camelCase")`).
        /// APPENDED: empty for a decl without any; a derive reads them through `std.meta.Struct`.
        attrs: Vec<Attr>,
    },
    /// `protocol Name:` (or `protocol Name[T]:`) — a nominal interface: a list of method
    /// signatures, each either required (body-less) or a default (with a body). A type satisfies it
    /// only when its declaration lists it (`struct Sq(Shape):`), as Rust's `impl P for T`.
    /// `type_params` is empty for a bare protocol; for `protocol Container[T]` the method signatures
    /// may reference `T`, and a bound names concrete args (`[X: Container[int]]`).
    Protocol {
        name: String,
        /// Source span of the declared-NAME token (`Bar` in `protocol Bar:`). Diagnostic-only
        /// (decl-site hover); runtime-inert, like `Struct::name_span`.
        name_span: Span,
        type_params: Vec<TypeParam>,
        methods: Vec<MethodSig>,
        /// The parent protocols its header lists: `protocol Vector(Add, Sub):` → `[Add, Sub]`; a
        /// bodyless `protocol Arithmetic(Add, Sub, Mul, Div)` is a bundle. A type satisfies it iff it
        /// satisfies every parent (transitively) AND has every method in `methods`. Empty for an
        /// ordinary protocol. Reuses [`Bound`] (name + optional `[args]`, as a type-param bound).
        embeds: Vec<Bound>,
        /// Doc-comment (see `Let::doc`). Runtime-inert; surfaced on hover for the protocol name.
        doc: Option<String>,
    },
    /// `enum Name:` (or `enum Name[T]:`) with its variants. `type_params` is empty for a
    /// non-generic enum; for `enum Tree[T]` a variant payload may reference `T`. Type-erased like
    /// generic structs — the parameters matter only to the checker.
    Enum {
        name: String,
        /// Source span of the declared-NAME token (`Col` in `enum Col:`). Diagnostic-only
        /// (decl-site hover); runtime-inert, like `Struct::name_span`.
        name_span: Span,
        type_params: Vec<TypeParam>,
        protocols: Vec<ListedProtocol>,
        variants: Vec<Variant>,
        methods: Vec<FnDecl>,
        /// Doc-comment (see `Let::doc`). Runtime-inert; surfaced on hover for the enum name.
        doc: Option<String>,
        /// Attributes on the line(s) above the declaration (see `Struct { attrs }`).
        attrs: Vec<Attr>,
    },
    /// `type Name = <type>` — a transparent type alias (`Name` is interchangeable with the aliased
    /// type everywhere; structural, not a distinct nominal type).
    TypeAlias {
        name: String,
        /// Source span of the declared-NAME token (`Id` in `type Id = int`). Diagnostic-only
        /// (decl-site hover); runtime-inert, like `Struct::name_span`.
        name_span: Span,
        ty: Type,
        /// Doc-comment (see `Let::doc`). Runtime-inert; surfaced on hover for the alias name.
        doc: Option<String>,
    },
    /// `if` / `elif` / `else`. Each `(cond, body)` is one branch; `elif` adds another
    /// branch; a final bare `else` is `else_block`.
    If {
        branches: Vec<(Expr, Block)>,
        else_block: Option<Block>,
    },
    /// `for target in iter:` — `iter` may be a range (`0..10`) or any iterable expression. `target`
    /// is one `Ident`, or a `Tuple` (`for k, (a, b) in m:`) that unpacks each element.
    For {
        target: Pattern,
        iter: Expr,
        body: Block,
    },
    /// `while cond:`.
    While { cond: Expr, body: Block },
    /// `match scrutinee:` with its arms.
    Match {
        scrutinee: Expr,
        arms: Vec<MatchArm>,
    },
    /// `return` with an optional value.
    Return(Option<Expr>),
    /// `yield <expr>` — produce a value from a generator function and suspend until the next
    /// `.next()` resumes the body. Generators hold live VM frame state (VM-only by construction).
    Yield(Expr),
    /// `defer <call>` (form 1) or `defer:` block (form 2) — register cleanup to run when the
    /// enclosing block/frame exits (normal return, `?` short-circuit, `break`/`continue`, or panic),
    /// in LIFO order. Form 1's receiver + arguments are evaluated at the `defer` statement (Go
    /// semantics); form 2's free variables are snapshotted by value at the `defer` point. The
    /// deferred body itself runs at scope exit.
    Defer(DeferTarget),
    /// `parallel:` — a structured-concurrency nursery. Spawned children run to completion at the
    /// block's dedent (the join barrier); the first child error aborts the rest and propagates.
    Parallel { body: Block },
    /// `spawn <call>` (form 1) or `spawn:` block (form 2) — register a task on the innermost
    /// enclosing `parallel:` nursery. Legal only inside a `parallel:` (checker-enforced). Under the
    /// sequential executor the task is registered here and run at the nursery's dedent.
    Spawn(SpawnTarget),
    /// `wait:` — Chezzi's `select`. Race the `recv`s in `arms`: block until whichever channel has a
    /// value first, bind what `recv` returns (`T!RecvError`) to the arm's target, and run that arm's
    /// body. Source-order poll (deterministic, not Go-random); a closed+empty arm is ready and binds
    /// `!RecvError` (D2); `else_block` (optional,
    /// last) is the non-blocking fallback. Recv-only — unbounded channels never block a `send`. See
    /// `docs/reference/concurrency/ §6d`.
    Wait {
        arms: Vec<WaitArm>,
        else_block: Option<Block>,
    },
    /// `break` — exit the innermost enclosing loop. Carries only its `Span` (via `Stmt`).
    Break,
    /// `continue` — skip to the next iteration of the innermost enclosing loop.
    Continue,
    /// `pass` — a no-op statement. Does nothing; compiles to no bytecode. A function whose body is a
    /// lone `pass` behaves exactly like a `return`-only body (falls off the end → nil). Valid in every
    /// statement-block position (fn/method body, if/elif/else, for/while, statement-match arm,
    /// concurrency block bodies). Carries only its `Span` (via `Stmt`).
    Pass,
    /// An `import …` statement.
    Import(Import),
    /// `extern "lib":` — a block of body-less C function signatures bound to a shared library.
    /// Each `fn` becomes a module-global callable dispatched at runtime via dlopen + libffi. v1
    /// marshals scalars only (int/float/bool/str→char*).
    Extern { lib: String, fns: Vec<ExternFn> },
    /// `native fn NAME(params) -> ret` / `native ctor NAME(params) -> ret` — a body-less universe-
    /// builtin SIGNATURE declared in Chezzi (prelude/std-only; rejected in user modules). The body is
    /// bound natively (name-keyed `do_builtin`/`CallPrint`), so the backends compile NOTHING for a
    /// native decl (never a callable user fn). The checker reads it as the signature source for the
    /// eight migrated universe builtins (`ord`/`chr`/`panic`/`int`/`float`/`str`/`bytes`/`bytearray`).
    Native(NativeDecl),
    /// `native struct NAME:` with an indented block of body-less field declarations — the TYPE-level
    /// analog of [`StmtKind::Native`] (prelude/std-only; rejected in user modules). Declares a native
    /// type's checker SIGNATURE (its field layout + type params) in Chezzi; the runtime layout + method
    /// dispatch stay native (name-keyed). The backends compile NOTHING for it (never a user struct).
    /// Fields are body-less; `methods` (phase 4c) are body-less `native fn` sigs harvested into the
    /// native type's method table (Socket/Listener's read/write/accept/close), checked via the normal
    /// method-resolution path — never compiled.
    NativeStruct {
        name: String,
        name_span: Span,
        type_params: Vec<TypeParam>,
        protocols: Vec<ListedProtocol>,
        fields: Vec<Field>,
        methods: Vec<NativeDecl>,
        /// Phase 4c-followup: BODIED Chezzi methods on a native handle (`fn lines(self) -> …: <body>`),
        /// mixed with the bodyless `native fn` sigs above on one native struct. Unlike `methods` (whose
        /// runtime dispatch stays native/name-keyed), these ARE compiled to bytecode (like an enum
        /// method — no `StructDef`/`tid`) and routed via `Program::native_methods`. Empty for the
        /// common bodyless-only native struct. Kept LAST so `..`-destructures elsewhere are untouched.
        bodied_methods: Vec<FnDecl>,
        span: Span,
        /// Doc-comment (see `Let::doc`): the contiguous `#` comment run immediately above the
        /// `native struct`. Surfaced by generated docs; runtime-inert.
        doc: Option<String>,
    },
    /// `native enum NAME[T…]:` with an indented block of body-less variants — the ENUM analog of
    /// [`StmtKind::NativeStruct`] (prelude/std-only; rejected in user modules). Declares a reserved
    /// builtin enum's variant SHAPE (variant names + payload types) in Chezzi. Phase 5b: file-backs the
    /// reserved `Option`/`Result` variant shape ADDITIVELY — the checker maps it onto the EXISTING
    /// reserved `Ty::Option`/`Ty::Result` (never a fresh nominal enum), while `?`/match exhaustiveness/
    /// `Ok`/`Err`/`Some`/`None` construction stay Rust-wired (the `.chz` decl is a drift-guarded shape
    /// MIRROR). The backends compile only its `bodied_methods` (never a user enum). Variants are body-less;
    /// `methods` (if any) are body-less `native fn` sigs with a leading bare `self` (harvest strips it),
    /// harvested into the enum's method table exactly like native-struct methods.
    /// `bodied_methods` (`Option.unwrap`) are Chezzi methods, compiled as a user enum's methods.
    NativeEnum {
        name: String,
        name_span: Span,
        type_params: Vec<TypeParam>,
        protocols: Vec<ListedProtocol>,
        variants: Vec<Variant>,
        methods: Vec<NativeDecl>,
        bodied_methods: Vec<FnDecl>,
        span: Span,
        /// Doc-comment (see `Let::doc`): the contiguous `#` comment run immediately above the
        /// `native enum`. Surfaced by generated docs; runtime-inert.
        doc: Option<String>,
    },
    /// `native type NAME` / `native type NAME = int|float` (TICKET-218) — a bodyless std-only type
    /// export. `underlying: None` is an opaque handle (`ptr`); `Some(int|float)` is a C width the
    /// program sees as that scalar (its C type lives in `cffi::width_ctype`). The backends compile
    /// NOTHING for it.
    NativeType {
        name: String,
        name_span: Span,
        underlying: Option<Type>,
        span: Span,
        /// Doc-comment (see `Let::doc`): the contiguous `#` comment run immediately above the
        /// `native type`. Surfaced by generated docs; runtime-inert.
        doc: Option<String>,
    },
    /// `assert <cond>` or `assert <cond>, <msg>` — fault with the assertion's source span if `cond`
    /// is false. `cond` must be `Bool`; `msg` (if present) must be `str`. If `cond` is a comparison
    /// (`<`/`<=`/`>`/`>=`/`==`/`!=`), the fault message renders both operand VALUES around the
    /// operator (`assertion failed: 3 == 4`, or `assertion failed: <msg> (3 == 4)` with a `msg`).
    /// Every other condition keeps the custom `msg` if given, else `"assertion failed"`.
    Assert { cond: Expr, msg: Option<Expr> },
    /// A bare expression used as a statement, e.g. `print(x)`.
    Expr(Expr),
}

impl StmtKind {
    /// The expression when this statement is a bare expression. Every other kind answers `None`.
    pub fn as_expr(&self) -> Option<&Expr> {
        match self {
            StmtKind::Expr(e) => Some(e),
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
            | StmtKind::Import(_)
            | StmtKind::Extern { .. }
            | StmtKind::Native(_)
            | StmtKind::NativeStruct { .. }
            | StmtKind::NativeEnum { .. }
            | StmtKind::NativeType { .. }
            | StmtKind::Assert { .. } => None,
        }
    }
}

/// A single C function signature inside an `extern "lib":` block — like a body-less [`FnDecl`],
/// mirroring [`MethodSig`] but carrying its own [`Span`] (for per-fn marshallability errors).
#[derive(Debug, Clone, PartialEq, borsh::BorshSerialize, borsh::BorshDeserialize)]
pub struct ExternFn {
    pub name: String,
    pub params: Vec<Param>,
    pub ret: Option<Type>,
    pub span: Span,
    /// A bare trailing `...` (C varargs, `fn printf(fmt: str, ...) -> int`): each call's surplus
    /// args are C variadic args. Distinct from Chezzi's `...xs: T`, which extern fns reject.
    pub c_variadic: bool,
}

/// Whether a [`NativeDecl`] is a first-class universe FUNCTION (`native fn`) or a non-first-class
/// scalar/type CONSTRUCTOR (`native ctor`). It agrees with `Builtin::first_class` (`base/builtin.rs`):
/// `Fn` ⇒ first-class (value-position use emits `LoadBuiltin`, typed `Ty::Func`); `Ctor` ⇒ never
/// first-class (uniform with a user struct ctor / `List` — value-position use is a checker error).
#[derive(Debug, Clone, Copy, PartialEq, Eq, borsh::BorshSerialize, borsh::BorshDeserialize)]
pub enum NativeKind {
    Fn,
    Ctor,
}

/// A body-less `native fn`/`native ctor` declaration (prelude/std-only). Like an [`ExternFn`] but for
/// an INTERNAL universe builtin: no library, and it carries the [`NativeKind`] first-class flag.
/// DYNAMIC-PARAM CONVENTION (native-decl-scoped, no user-facing `any`): an UNANNOTATED param (`ty ==
/// None`) means the dynamic "accepts anything" type (`Ty::Unknown`); a missing `-> ret` (`ret ==
/// None`) means native-controlled/never (`Ty::Unknown` return, e.g. `panic`).
#[derive(Debug, Clone, PartialEq, borsh::BorshSerialize, borsh::BorshDeserialize)]
pub struct NativeDecl {
    pub name: String,
    pub name_span: Span,
    pub kind: NativeKind,
    /// The decl's OWN generic type params (`native fn map[U](...)`), empty for the common case. On a
    /// native METHOD they are the method's own `[U]` (distinct from the enclosing `native struct`'s
    /// `[T]`); the harvest lands them on the method's `FnSig.type_params` so it routes through the
    /// generic-method inference path. A module-level `native fn` may also carry them.
    pub type_params: Vec<TypeParam>,
    pub params: Vec<Param>,
    pub ret: Option<Type>,
    /// `where T: Comparable` bounds declared after the signature (empty when absent). For a native
    /// METHOD sig they name the enclosing `native struct`'s type param and are enforced at each call
    /// site (e.g. `List.sort`'s `where T: Comparable`); runtime-inert (the compiler never reads it).
    pub where_bounds: Vec<TypeParam>,
    pub span: Span,
    /// Doc-comment: the contiguous run of `#` comment lines immediately above this `native fn` /
    /// `native ctor` (blank line detaches; one leading `# ` stripped per line). `std/*.chz` is the
    /// ONE owner of a native decl's one-line doc: the harvest copies this onto `FnSig::doc`, which
    /// is what hover and completion read. Purely informational (surfaced by the editor surface);
    /// runtime-inert — never read by desugar/compiler/vm (mirrors `FnDecl::doc`).
    pub doc: Option<String>,
}

/// The target of a `defer` statement: a single call (`defer f(x)` / `defer obj.m(x)`) or an
/// indented block (`defer:`), the same two forms as [`SpawnTarget`]: form 1 sidesteps the
/// single-expression closure limit for the common case; form 2 allows a multi-statement cleanup
/// body that runs top-to-bottom at scope exit (LIFO relative to other `defer`s). Unlike `spawn`,
/// the block runs in the same task, so its captured free variables are not read-only.
#[derive(Debug, Clone, PartialEq, borsh::BorshSerialize, borsh::BorshDeserialize)]
pub enum DeferTarget {
    /// `defer f(args)` / `defer obj.m(args)` — always an `ExprKind::Call`: the parser builds this
    /// arm from a call only (`Parser::parse_task_call`).
    Call(Expr),
    /// `defer:` followed by an indented block.
    Block(Block),
}

/// The target of a `spawn` statement: a named call (`spawn f(x)`) or an anonymous indented block
/// (`spawn:`). Form 1 sidesteps the single-expression closure limit for the common case; form 2
/// allows a multi-statement task body.
#[derive(Debug, Clone, PartialEq, borsh::BorshSerialize, borsh::BorshDeserialize)]
pub enum SpawnTarget {
    /// `spawn f(args)` — always an `ExprKind::Call`: the parser builds this arm from a call only
    /// (`Parser::parse_task_call`).
    Call(Expr),
    /// `spawn:` followed by an indented block.
    Block(Block),
}

/// One arm of a `wait:` — either a recv-arm `<target> (:= | =) <chan>.recv(): <body>` or a send-arm
/// `<chan>.send(v): <body>`. The parser decides the arm's shape (any other head is a parse error);
/// the checker decides that `chan` is a `Channel` and that the value fits it.
/// An optional `if <guard>` after the head switches the arm off when false (§6d): the guard runs
/// once on entry, before the arm's operands, and cannot see the arm's binding.
#[derive(Debug, Clone, PartialEq, borsh::BorshSerialize, borsh::BorshDeserialize)]
pub struct WaitArm {
    pub kind: WaitArmKind,
    pub guard: Option<Expr>,
    pub body: Block,
    pub span: Span,
}

/// The two `wait:` arm shapes. A recv-arm blocks until its channel has a value (bound per `target`);
/// a send-arm blocks until its channel can accept `v` (bounded-with-space / unbounded / closed →
/// faults), then runs its body binding nothing. Both are gated on readiness and selected in
/// deterministic source order (§6d).
#[derive(Debug, Clone, PartialEq, borsh::BorshSerialize, borsh::BorshDeserialize)]
pub enum WaitArmKind {
    /// `x := ch.recv():` / `y = ch.recv():` / `_ := ch.recv():` — `chan` is evaluated once.
    Recv { target: Pattern, chan: Expr },
    /// `ch.send(v):` — `chan` then `value` are evaluated once, in that order.
    Send { chan: Expr, value: Expr },
}

#[derive(Debug, Clone, Copy, PartialEq, borsh::BorshSerialize, borsh::BorshDeserialize)]
pub enum AssignOp {
    Eq,        // =
    PlusEq,    // +=
    MinusEq,   // -=
    StarEq,    // *=
    SlashEq,   // /=
    PercentEq, // %=
    AmpEq,     // &=
    PipeEq,    // |=
    CaretEq,   // ^=
    ShlEq,     // <<=
    ShrEq,     // >>=
}

impl AssignOp {
    /// The binary operator a compound-assignment desugars to (`x += v` ⇒ `x = x + v`). `Eq` has no
    /// underlying binary op. Shared by the compiler and checker so both lower identically.
    pub fn to_binop(self) -> Option<BinaryOp> {
        Some(match self {
            AssignOp::Eq => return None,
            AssignOp::PlusEq => BinaryOp::Add,
            AssignOp::MinusEq => BinaryOp::Sub,
            AssignOp::StarEq => BinaryOp::Mul,
            AssignOp::SlashEq => BinaryOp::Div,
            AssignOp::PercentEq => BinaryOp::Mod,
            AssignOp::AmpEq => BinaryOp::BitAnd,
            AssignOp::PipeEq => BinaryOp::BitOr,
            AssignOp::CaretEq => BinaryOp::BitXor,
            AssignOp::ShlEq => BinaryOp::Shl,
            AssignOp::ShrEq => BinaryOp::Shr,
        })
    }
}

/// An attribute on a declaration or member: `@macro` (no args) or `@generated_by(derive_schema)`
/// (one or more expression args). Attributes are line-scoped in M1: `@name` and an optional
/// `(args)` list, then the line end, then the declaration it decorates.
#[derive(Debug, Clone, PartialEq, borsh::BorshSerialize, borsh::BorshDeserialize)]
pub struct Attr {
    pub name: String,
    /// Source span of the attribute-NAME token (after the `@`). Diagnostic-only.
    pub name_span: Span,
    /// Parenthesized arguments, in source order. Empty for a bare `@name`.
    pub args: Vec<Expr>,
    /// Each argument as written, as in [`ExprKind::MacroCall`].
    pub arg_sources: Vec<SourceText>,
    /// Span of the `@` that opens the attribute.
    pub span: Span,
}

/// A function definition — used both for top-level `fn`s and `struct` methods.
#[derive(Debug, Clone, PartialEq, borsh::BorshSerialize, borsh::BorshDeserialize)]
pub struct FnDecl {
    pub name: String,
    /// Attributes written on the line(s) above the `fn` (`@macro`, `@generated_by(m)`). Empty when
    /// there are none. M1 stores them; the expansion runner (M3) reads them.
    pub attrs: Vec<Attr>,
    /// Source span of the function-NAME token. Diagnostic metadata for editor tooling (the LSP
    /// semantic-token overlay marks the decl name `function`), AND, since W13-21, the compiler reads
    /// it into `FnComp::decl_span`/`Proto::decl_span`: it is the coordinate a manifest entrypoint's
    /// synthetic call site reports, in place of a bare `line 1, col 1`. `Field.name_span` stays
    /// runtime-inert.
    pub name_span: Span,
    /// Generic type parameters: `fn max[T: Comparable](…)`. Empty for non-generic fns/methods.
    pub type_params: Vec<TypeParam>,
    /// `where T: Comparable` bounds declared after the signature (empty when absent). Kept SEPARATE
    /// from `type_params` by the parser; the checker (`fn_sig`) merges each entry's bounds into the
    /// matching-named `type_params` entry, so the existing generic-call bound machinery enforces them.
    /// A where entry naming no declared type parameter is a checker error. Runtime-inert (behavior-neutral).
    pub where_bounds: Vec<TypeParam>,
    pub params: Vec<Param>,
    pub ret: Option<Type>, // None ⇒ returns nothing
    pub body: Block,
    /// True if the body contains a `yield` (computed by the parser). A generator function is not
    /// run on call — it allocates a suspendable generator object. Experimental, VM-only.
    pub is_generator: bool,
    /// True if declared with a `test` modifier (`test fn …`). A free `test fn` is an independent
    /// test; a `test fn name(self)` method makes its struct a test suite. `chezzi test` discovers
    /// these by this compiler-set tag (no name-prefix scan). Default `false` everywhere else.
    pub is_test: bool,
    /// True iff the body is the INLINE form (`: <stmt>` on the same line) AND that single statement
    /// is a bare expression. Such a body IMPLICITLY RETURNS the expression's value — exactly like a
    /// closure `fn(x): expr` — instead of evaluating it and falling through to nil. Computed by the
    /// parser (it alone knows the body was written inline vs. a 1-statement indented block, which the
    /// `Block = Vec<Stmt>` shape otherwise erases). `false` for multiline bodies, non-expr inline
    /// bodies (`: x = 5`, `: return e`), and generators.
    pub inline_expr_body: bool,
    /// Doc-comment: the contiguous run of `#` comment lines immediately above this `fn` (blank line
    /// detaches; one leading `# ` stripped per line, lines joined with `\n`). Covers free fns AND
    /// every method / static / associated fn (they all reuse `FnDecl`). Purely informational
    /// (surfaced on LSP hover); runtime-inert — never read by desugar/compiler/vm, so it is
    /// behavior-neutral (mirrors `name_span`).
    pub doc: Option<String>,
}

/// A generic type parameter declaration: `T`, `T: Comparable`, `T: Add + Mul`, or a parameterized
/// bound `S: Iterator[T]`. `bounds` lists the protocols the instantiating type must satisfy
/// (empty = unbounded).
#[derive(Debug, Clone, PartialEq, borsh::BorshSerialize, borsh::BorshDeserialize)]
pub struct TypeParam {
    pub name: String,
    /// Source span of the param-NAME token (`T` in `fn id[T]` / `struct Box[T]`). Diagnostic-only
    /// (the LSP records a decl-site hover at the type-param name); runtime-inert, like
    /// `Param.name_span`. `Span::default()` for any synthesized type param.
    pub name_span: Span,
    pub bounds: Vec<Bound>,
}

/// A function or closure parameter. `ty` is `None` for closure params, whose types are inferred.
/// `default` is `Some` for a defaulted param (`x: int = 10`). The default may be any expression that
/// does not reference another parameter (the desugar pass enforces this and fills it in at omitting
/// call sites). Free functions and struct methods allow defaults; closures do not.
#[derive(Debug, Clone, PartialEq, borsh::BorshSerialize, borsh::BorshDeserialize)]
pub struct Param {
    pub name: String,
    /// Source span of the parameter-NAME token. Diagnostic-only (LSP overlay marks params
    /// `parameter`); runtime-inert, like `Field.name_span`. `Span::default()` for synthesized params.
    pub name_span: Span,
    pub ty: Option<Type>,
    pub default: Option<Expr>,
    /// True for a variadic parameter (`fn f(...args: T)`) — collects surplus trailing positional
    /// arguments into a fresh `List[T]`. At most one per signature; must carry an element type
    /// annotation; may not carry a default. Everything after it is keyword-only. The desugar pass
    /// collapses the surplus positionals into a `List` literal, so the function still compiles to a
    /// single `List[T]` param slot and the flag goes unread after that.
    pub is_variadic: bool,
}

/// The receiver's name. THE one owner of "is this the receiver `self`" as a spelling: a parameter,
/// an identifier or a label named `self` is tested with [`is_self_name`] and built from this.
pub const SELF: &str = "self";

/// Whether `name` is the receiver `self`. Whether a `self` parameter is a VALID receiver (first,
/// no default, owner-typed) is the checker's `receiver`.
pub fn is_self_name(name: &str) -> bool {
    name == SELF
}

impl Param {
    /// Whether this parameter is named `self`.
    pub fn is_self(&self) -> bool {
        is_self_name(&self.name)
    }
}

impl FnDecl {
    /// Whether the first parameter is named `self`: a method with a receiver. No such parameter
    /// means a static (associated) method or a free fn.
    pub fn takes_self(&self) -> bool {
        self.params.first().is_some_and(Param::is_self)
    }
}

/// A struct field: `name: Type`, optionally with a default (`name: Type = expr`). A defaulted field
/// is filled in by the desugar pass when a constructor call omits it. The default may be any
/// expression that does not reference another field.
#[derive(Debug, Clone, PartialEq, borsh::BorshSerialize, borsh::BorshDeserialize)]
pub struct Field {
    pub name: String,
    /// Attributes on the line(s) above the field (`@skip`). Empty when there are none.
    pub attrs: Vec<Attr>,
    /// Source span of the field-NAME token. Diagnostic-only (LSP overlay marks struct field decls
    /// `property`); runtime-inert, like `ExprKind::Field.name_span`.
    pub name_span: Span,
    pub ty: Type,
    pub default: Option<Expr>,
    /// The default as written: a macro sees it as syntax, like an argument.
    pub default_source: Option<SourceText>,
    /// Doc-comment (see `Let::doc`): the contiguous `#` comment run immediately above the field.
    /// Surfaced by `std.meta.Field.doc` and generated docs; runtime-inert.
    pub doc: Option<String>,
}

/// An enum variant: `Circle(int)` → payload `[int]`; `Point` → payload `[]`.
#[derive(Debug, Clone, PartialEq, borsh::BorshSerialize, borsh::BorshDeserialize)]
pub struct Variant {
    pub name: String,
    /// Attributes on the line(s) above the variant (`@skip`). Empty when there are none.
    pub attrs: Vec<Attr>,
    /// Source span of the variant-NAME token. Diagnostic-only (the editor records a decl-site hover
    /// here showing the variant's ctor signature); runtime-inert — never read by
    /// desugar/compiler/vm, exactly like `Field.name_span` / `FnDecl.name_span`. Synthesized
    /// variants (none today) should use `Span::default()`.
    pub name_span: Span,
    pub payload: Vec<Type>,
    /// Doc-comment (see `Let::doc`): the contiguous `#` comment run immediately above the variant.
    /// Surfaced by `std.meta.Variant.doc` and generated docs; runtime-inert.
    pub doc: Option<String>,
}

/// One arm of a `match`: `pattern [if guard]: body`.
#[derive(Debug, Clone, PartialEq, borsh::BorshSerialize, borsh::BorshDeserialize)]
pub struct MatchArm {
    /// Source position of the arm's first pattern token. Diagnostic-only: the checker reports
    /// arm-level pattern errors here. Runtime-inert; never read by desugar/compiler/vm.
    pub span: Span,
    pub pattern: Pattern,
    /// Optional `if <expr>` guard. The arm matches only if the pattern binds AND the guard (a bool,
    /// evaluated with the pattern's bindings in scope) is true; otherwise control falls through to
    /// the next arm. A guarded arm is never irrefutable (does not contribute to exhaustiveness).
    pub guard: Option<Expr>,
    pub body: Block,
}

/// A match pattern. Variant patterns with optional sub-patterns (`Circle(r)`, `Ok(v)`, `Point`,
/// `None`, `Cons(h, Some(t))`), tuple patterns (`(a, b)`, `(0, x)` — gap #15), literal patterns
/// (`0`, `1.5`, `"a"`, `true`) against int/float/str/bool scrutinees, a plain binding name in a sub-position,
/// and a `_` wildcard catch-all. Sub-patterns nest arbitrarily (`Variant`/`Tuple` bindings are
/// themselves `Pattern`s).
#[derive(Debug, Clone, PartialEq, borsh::BorshSerialize, borsh::BorshDeserialize)]
pub enum Pattern {
    /// A binding name in a sub-position (a variant payload slot or tuple element), e.g. the `h` and
    /// `t` in `Cons(h, t)` or the `a`/`b` in `(a, b)`. A bare identifier at the *top* of an arm is a
    /// nullary `Variant` instead (it names a variant like `None`). The `Span` is the binding-name
    /// token's source position — diagnostic-only (the LSP records a decl-site hover there);
    /// runtime-inert (pattern matching routes by NAME and ignores the span, like `Param.name_span`).
    Ident(String, Span, NodeId),
    Variant {
        name: String,
        /// Equality-neutral identity of the pattern head; see [`NodeId`].
        id: NodeId,
        bindings: Vec<Pattern>,
        /// Optional `Enum.` qualifier from `case Enum.Variant:` (`None` for the bare `case Variant:`).
        /// A pure spelling aid: validated by the checker, then ignored at runtime (variant names
        /// are globally unique, so `name` alone still identifies the variant).
        enum_name: Option<String>,
        /// Optional leading module binder from `module.Enum.Variant:` (`None` for the bare/from-import
        /// `Enum.Variant:` form). The binder is the bound module name (last path segment or `as`
        /// alias), mirroring construction (`geo.Color.Red`). Like `enum_name`, a pure spelling aid:
        /// the checker validates the module is bound and owns the enum, then the runtime ignores it
        /// (the resolved variant identity is identical to the bare form, so runtime is byte-identical).
        module_name: Option<String>,
    },
    /// A tuple pattern, e.g. `(a, b)` or `(0, _)`. Two-or-more elements (matches a tuple value).
    Tuple(Vec<Pattern>),
    /// An int/float/str/bool literal pattern. A float literal matches by `==` (`-0.0` matches
    /// `0.0`; no NaN literal exists) and, like an int one, never makes a `match` exhaustive.
    Literal(LitPattern),
    /// An integer range pattern `start..end` (matches `start <= v < end`) or `start..=end`
    /// (`inclusive`; matches `start <= v <= end`). Int-only; refutable (never irrefutable / never
    /// makes a match exhaustive).
    Range {
        start: i64,
        end: i64,
        inclusive: bool,
    },
    /// The `_` catch-all arm.
    Wildcard,
    /// An or-pattern `p1 | p2 | ...` — matches if ANY alternative matches (first match wins).
    /// Always holds two-or-more alternatives (a single primary parses to that primary unchanged).
    /// Every alternative must bind the same set of variables with unifiable types; the agreed set
    /// is declared once. Irrefutable iff every alternative is.
    Or(Vec<Pattern>),
    /// A carrier pattern: `?p` matches a present `T?` or a successful `T!E` and matches its
    /// payload against `p`; `!p` matches the error of a `T!E`. The checker records which variant
    /// the head means on `id` (`Checker::carrier_variant`); no later phase re-derives it.
    Carrier {
        tag: CarrierTag,
        inner: Box<Pattern>,
        /// Equality-neutral identity of the pattern head; see [`NodeId`].
        id: NodeId,
    },
}

impl Pattern {
    /// The names a pattern binds, in order, with each name's span: a binding target (`:=`, `for`,
    /// comprehension, wait arm) and a `match` arm alike. `Wildcard`, `Literal` and `Range` bind
    /// none. An `Or` lists every alternative.
    pub fn binders(&self) -> Vec<(&str, Span)> {
        self.bare_names()
            .into_iter()
            .map(|node| match node {
                Pattern::Ident(name, span, _) => (name.as_str(), *span),
                // The variant head carries no span.
                Pattern::Variant { name, .. } => (name.as_str(), Span::default()),
                Pattern::Tuple(_)
                | Pattern::Or(_)
                | Pattern::Carrier { .. }
                | Pattern::Literal(_)
                | Pattern::Range { .. }
                | Pattern::Wildcard => unreachable!("bare_names yields name nodes only"),
            })
            .collect()
    }

    /// The names `binders` lists, each with the id of its node.
    pub fn bare_ids(&self) -> impl Iterator<Item = (&str, NodeId)> {
        self.bare_names().into_iter().filter_map(|node| {
            if let Pattern::Ident(name, _, id) | Pattern::Variant { name, id, .. } = node {
                Some((name.as_str(), *id))
            } else {
                None
            }
        })
    }

    /// THE one walk over a pattern's bare-name nodes, in order: each `Ident` and each bare,
    /// payload-free, unqualified head (`whole:`, TICKET-139/W14-1 + DEC-107). Such a head is a
    /// whole-value catch-all binder or, when a variant of that name is in scope, the variant
    /// (Rust's rule); a reader that knows the resolution (the compiler's `pat_is_variant`) filters
    /// the variants out, and `binders` over-collects them, which capture analysis needs (a missed
    /// binder is a slot that is never boxed). An `Or` lists every alternative.
    pub fn bare_names(&self) -> Vec<&Pattern> {
        let mut out = Vec::new();
        self.collect_bare_names(&mut out);
        out
    }

    fn collect_bare_names<'a>(&'a self, out: &mut Vec<&'a Pattern>) {
        match self {
            Pattern::Ident(..) => out.push(self),
            Pattern::Variant {
                bindings,
                enum_name: None,
                module_name: None,
                ..
            } if bindings.is_empty() => out.push(self),
            Pattern::Variant { bindings, .. } => {
                for sub in bindings {
                    sub.collect_bare_names(out);
                }
            }
            Pattern::Tuple(subs) | Pattern::Or(subs) => {
                for sub in subs {
                    sub.collect_bare_names(out);
                }
            }
            Pattern::Carrier { inner, .. } => inner.collect_bare_names(out),
            Pattern::Literal(_) | Pattern::Range { .. } | Pattern::Wildcard => {}
        }
    }

    /// The names of the nodes `bare_names` lists, to rename them.
    pub fn bare_names_mut(&mut self) -> Vec<&mut String> {
        match self {
            Pattern::Ident(name, ..) => vec![name],
            Pattern::Variant {
                name,
                bindings,
                enum_name: None,
                module_name: None,
                ..
            } if bindings.is_empty() => vec![name],
            Pattern::Variant { bindings: subs, .. } | Pattern::Tuple(subs) | Pattern::Or(subs) => {
                subs.iter_mut().flat_map(Self::bare_names_mut).collect()
            }
            Pattern::Carrier { inner, .. } => inner.bare_names_mut(),
            Pattern::Literal(_) | Pattern::Range { .. } | Pattern::Wildcard => Vec::new(),
        }
    }

    /// The names `binders` lists, owned.
    pub fn binder_names(&self) -> Vec<String> {
        self.binders()
            .into_iter()
            .map(|(name, _)| name.to_string())
            .collect()
    }

    /// True for a target that binds one slot: a name (`Ident`) or a blank (`Wildcard`). Only such a
    /// target carries a type annotation or a counting range.
    pub fn is_one_slot(&self) -> bool {
        match self {
            Pattern::Ident(..) | Pattern::Wildcard => true,
            Pattern::Tuple(_)
            | Pattern::Variant { .. }
            | Pattern::Literal(_)
            | Pattern::Range { .. }
            | Pattern::Or(_)
            | Pattern::Carrier { .. } => false,
        }
    }

    /// `Some(name)` only for a single-name target (`Ident`).
    pub fn target_ident(&self) -> Option<&str> {
        match self {
            Pattern::Ident(name, _, _) => Some(name.as_str()),
            Pattern::Tuple(_)
            | Pattern::Wildcard
            | Pattern::Variant { .. }
            | Pattern::Literal(_)
            | Pattern::Range { .. }
            | Pattern::Or(_)
            | Pattern::Carrier { .. } => None,
        }
    }
}

/// Which side of a carrier a `?p` / `!p` pattern (or an `else` guard) tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, borsh::BorshSerialize, borsh::BorshDeserialize)]
pub enum CarrierTag {
    /// `?p`: the present value of a `T?`, the success value of a `T!E`.
    Present,
    /// `!p`: the error of a `T!E`.
    Error,
}

impl CarrierTag {
    /// The one spelling of a carrier pattern in a message.
    pub fn pattern_text(self) -> &'static str {
        match self {
            CarrierTag::Present => "?_",
            CarrierTag::Error => "!_",
        }
    }
}

/// A literal value usable as a `match` pattern.
#[derive(Debug, Clone, PartialEq, borsh::BorshSerialize, borsh::BorshDeserialize)]
pub enum LitPattern {
    Int(i64),
    Float(f64),
    Str(String),
    Bool(bool),
}

/// Is `name` the bound name of the resolver's synthetic full-path import (TICKET-175)? An un-aliased
/// `import a.b` also binds the module under the dotted alias `a.b`, which no source alias can spell.
pub fn is_full_path_bind(name: &str) -> bool {
    name.contains('.')
}

/// The four import forms (syntax.md §12).
///
/// `PartialEq` is hand-written (NOT derived) so the bound-NAME spans are EQUALITY-NEUTRAL (mirrors
/// `Type`'s `Named` span): the spans are pure editor-tooling metadata (the LSP records a decl-site
/// hover at the bound import name); making position flip equality would break the parser tests that
/// compare whole `Import`s and is semantically meaningless (runtime-inert, never read by a backend).
#[derive(Debug, Clone, borsh::BorshSerialize, borsh::BorshDeserialize)]
pub enum Import {
    /// `import a.b.c` or `import a.b.c as alias`.
    Module {
        path: Vec<String>,
        alias: Option<String>,
        /// Source span of the BOUND-NAME token: the `as` alias token when present, else the last
        /// path segment (`math` in `import std.math`, `m` in `import std.math as m`). Diagnostic-only
        /// (decl-site hover); equality-neutral, runtime-inert. `Span::default()` for synthesized.
        name_span: Span,
    },
    /// `import n1, n2 as a, … from a.b` — each name with an optional alias.
    From {
        path: Vec<String>,
        names: Vec<(String, Option<String>)>,
        /// Source span of each BOUND-NAME token, parallel to `names` (same order/length): the `as`
        /// alias token when present, else the member token. Diagnostic-only (decl-site hover);
        /// equality-neutral, runtime-inert.
        name_spans: Vec<Span>,
        /// Source span of each MEMBER token (`foo` in `foo as f`), parallel to `names`: what a rename
        /// of the declaration edits. Equality-neutral, as `name_spans`.
        member_spans: Vec<Span>,
    },
    /// `import V1, V2 as a, … from Enum` — enum variants bound as bare names (TICKET-229, R3b).
    /// Never produced by the parser: [`classify_variant_imports`] rewrites a one-segment
    /// [`Import::From`] into it when the file is loaded.
    Variants {
        enum_name: String,
        names: Vec<(String, Option<String>)>,
        /// As [`Import::From::name_spans`].
        name_spans: Vec<Span>,
    },
}

/// Decide, once per loaded file, which `import V from X` statements import enum VARIANTS. A
/// top-level one-segment `import … from X` becomes [`Import::Variants`] exactly when no module `X`
/// resolves (`module_exists`) and `X` is a top-level `enum` / `native enum` of this file or a name
/// a top-level from-import of this file binds. A module that resolves always wins.
pub fn classify_variant_imports(m: &mut Module, module_exists: &dyn Fn(&str) -> bool) {
    let mut enum_like: std::collections::HashSet<String> = std::collections::HashSet::new();
    for s in &m.stmts {
        match &s.kind {
            StmtKind::Enum { name, .. } | StmtKind::NativeEnum { name, .. } => {
                enum_like.insert(name.clone());
            }
            StmtKind::Import(Import::From { names, .. }) => {
                enum_like.extend(names.iter().map(|(n, a)| a.clone().unwrap_or(n.clone())));
            }
            StmtKind::Let { .. }
            | StmtKind::Assign { .. }
            | StmtKind::Fn(_)
            | StmtKind::Struct { .. }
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
            | StmtKind::Pass
            | StmtKind::Import(_)
            | StmtKind::Extern { .. }
            | StmtKind::Native(_)
            | StmtKind::NativeStruct { .. }
            | StmtKind::NativeType { .. }
            | StmtKind::Assert { .. }
            | StmtKind::Expr(_) => {}
        }
    }
    for s in &mut m.stmts {
        let StmtKind::Import(imp) = &mut s.kind else {
            continue;
        };
        let Import::From {
            path,
            names,
            name_spans,
            ..
        } = imp
        else {
            continue;
        };
        let [x] = path.as_slice() else {
            continue;
        };
        if enum_like.contains(x) && !module_exists(x) {
            *imp = Import::Variants {
                enum_name: x.clone(),
                names: std::mem::take(names),
                name_spans: std::mem::take(name_spans),
            };
        }
    }
}

/// Hand-written so the bound-NAME spans are EQUALITY-NEUTRAL (see the `Import` doc): everything else
/// is a structural field-by-field comparison, exactly as a derive would produce.
impl PartialEq for Import {
    fn eq(&self, other: &Import) -> bool {
        match (self, other) {
            (
                Import::Module {
                    path: p1,
                    alias: a1,
                    ..
                },
                Import::Module {
                    path: p2,
                    alias: a2,
                    ..
                },
            ) => p1 == p2 && a1 == a2,
            (
                Import::From {
                    path: p1,
                    names: n1,
                    ..
                },
                Import::From {
                    path: p2,
                    names: n2,
                    ..
                },
            ) => p1 == p2 && n1 == n2,
            (
                Import::Variants {
                    enum_name: e1,
                    names: n1,
                    ..
                },
                Import::Variants {
                    enum_name: e2,
                    names: n2,
                    ..
                },
            ) => e1 == e2 && n1 == n2,
            _ => false,
        }
    }
}

/// **The single source of truth for "how few arguments may this declaration be entered with".**
///
/// A caller that omits trailing defaulted arguments simply pushes fewer values; the callee's own
/// prologue fills the rest from the declared defaults (`vm::op::Op::JumpIfProvided`). That
/// only works for a SUFFIX — a short call cannot express a hole before a supplied argument — and
/// only when nothing else occupies the trailing slots.
///
/// Called by BOTH the checker (`FnSig::min_params`, which decides what is accepted) and the compiler
/// (`Proto::min_arity` + the prologue, which decides what can actually be lowered). They must agree
/// by construction: the compiler is type-blind, so a checker that accepted a shorter call than the
/// compiler emitted a prologue for would be a check-clean program that faults at runtime — the
/// recurring soundness class in this codebase.
///
/// Returns `params.len()` (i.e. "no short entry") when:
///   * no trailing parameter carries a default;
///   * `has_witness_params` — M24's hidden witness arguments are appended AFTER the declared ones,
///     so a short declared count would land a witness in a defaulted slot.
///
/// A VARIADIC parameter is never short-entered: every call site supplies the pack, so only the
/// defaults after it are callee-filled (the result is at least the pack's index plus one).
pub fn min_callable_params(params: &[Param], has_witness_params: bool) -> usize {
    if has_witness_params {
        return params.len();
    }
    let mut first = params.len();
    while first > 0 && params[first - 1].default.is_some() {
        first -= 1;
    }
    // Every call site supplies the variadic pack (the surplus collapse is a call-site rewrite), so
    // only the defaults AFTER the pack are callee-filled: the pack slot itself is never omitted.
    match params.iter().position(|p| p.is_variadic) {
        Some(v) => first.max(v + 1),
        None => first,
    }
}

// ===== types =====

/// Whether a function TYPE ends in a variadic parameter, and which kind. The one owner of the
/// fact: the parser sets it, `Ty::Func` carries it, and every comparison reads it.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, borsh::BorshSerialize, borsh::BorshDeserialize,
)]
pub enum Variadic {
    /// No variadic parameter.
    No,
    /// A Chezzi `...T`: the LAST param is the pack, its element type `T` (the callee's slot is `List[T]`).
    Pack,
    /// A C `...` after the last param (an `extern` fn's varargs); it has no Chezzi type.
    C,
}

/// A type annotation: `int`, `str`, `Point`, or a generic `list[int]`, `map[K, V]`, `Result[int]`.
///
/// `PartialEq` is hand-written (NOT derived) so the `Named` span is EQUALITY-NEUTRAL: two
/// `Type::Named` with the same name compare equal regardless of their source spans. The span is pure
/// editor-tooling metadata (the LSP overlay marks type references `type`); making position flip
/// equality would break the parser tests that compare whole `Type`s and is semantically meaningless
/// (no non-test code compares `Type`s — all uses are `matches!`/`if let`). Runtime-inert.
#[derive(Debug, Clone, borsh::BorshSerialize, borsh::BorshDeserialize)]
pub enum Type {
    /// A bare type name (`int`, `Point`, `T`). `span` points at the name token (diagnostic-only,
    /// equality-neutral — see the type-level doc; `Span::default()` for a synthesized annotation).
    /// The span's ONLY reader is the lib-only `editor` semantic-token overlay; the default `chezzi`
    /// bin doesn't compile `editor`, so allow the bin's dead-code lint (same reason `HoverKind`'s
    /// editor-only variants do).
    Named {
        name: String,
        #[allow(dead_code)]
        span: Span,
    },
    /// A module-qualified user type: `geo.Point` / `geo.Box[int]`. `module` is the bound
    /// last-segment/alias name (the SAME name a function call `geo.ping()` uses); `name` is the type
    /// in that module; `args` carries any generic type arguments (`geo.Box[int]` ⇒ args `[int]`,
    /// empty for a non-generic qualified type). The checker resolves it through `imported_modules` →
    /// the target module's `ModuleSig`. Mirrors how a function is reached via the bound module name.
    Qualified {
        module: String,
        name: String,
        args: Vec<Type>,
    },
    /// A generic instantiation `Head[args]` (`List[int]`, `Map[K, V]`, `Heap[int]`). The trailing
    /// `Span` points at the HEAD-name token (`List`/`Heap`) — diagnostic-only, equality-neutral (see
    /// the type-level doc; `Span::default()` for a synthesized annotation). Its only reader is the
    /// lib-only `editor` hover/semantic-token overlay (the default `chezzi` bin doesn't compile
    /// `editor`), so allow the bin's dead-code lint, exactly like `Named`'s span.
    Generic(String, Vec<Type>, #[allow(dead_code)] Span),
    Func {
        params: Vec<Type>,
        ret: Box<Type>,
        /// Optional Swift-style parameter labels (parallel to `params`; `None` for a bare param).
        /// SURFACE-ONLY — equality-neutral (see `PartialEq`): `fn(str)->nil` and `fn(name:str)->nil`
        /// are the SAME annotation. Carried through `resolve_type` onto `Ty::Func` so a value call
        /// through this type can resolve keyword arguments.
        labels: Vec<Option<String>>,
        /// Whether the type's last parameter is variadic. PART of the type (Go: `func(...int)` and
        /// `func([]int)` differ), so the hand `PartialEq` compares it.
        variadic: Variadic,
    },
    /// `(T1, T2, …)` — a tuple type (always ≥2 elements; a 1-element `(T)` unwraps to `T`).
    Tuple(Vec<Type>),
    /// `None` — the void type: a return type, or the success side of `None!E` (also spelled `!E`).
    Nil(Span),
}

impl Type {
    /// A bare `Type::Named` with a SYNTHESIZED (default) span — for callers that have only a name
    /// (the checker building an annotation from an inferred name, test literals, desugar). The span
    /// is equality-neutral, so this compares equal to a parser-built `Named` of the same name.
    pub fn named(name: impl Into<String>) -> Type {
        Type::Named {
            name: name.into(),
            span: Span::default(),
        }
    }
}

/// Hand-written so the `Named` span is EQUALITY-NEUTRAL (see the `Type` doc): everything else is a
/// structural field-by-field comparison, exactly as a derive would produce.
impl PartialEq for Type {
    fn eq(&self, other: &Type) -> bool {
        match (self, other) {
            (Type::Named { name: a, .. }, Type::Named { name: b, .. }) => a == b,
            (
                Type::Qualified {
                    module: m1,
                    name: n1,
                    args: a1,
                },
                Type::Qualified {
                    module: m2,
                    name: n2,
                    args: a2,
                },
            ) => m1 == m2 && n1 == n2 && a1 == a2,
            (Type::Generic(n1, a1, ..), Type::Generic(n2, a2, ..)) => n1 == n2 && a1 == a2,
            // Labels are surface-only (SE-0111): equality-neutral, exactly like the `Named` span.
            (
                Type::Func {
                    params: p1,
                    ret: r1,
                    variadic: v1,
                    ..
                },
                Type::Func {
                    params: p2,
                    ret: r2,
                    variadic: v2,
                    ..
                },
            ) => p1 == p2 && r1 == r2 && v1 == v2,
            (Type::Tuple(t1), Type::Tuple(t2)) => t1 == t2,
            (Type::Nil(_), Type::Nil(_)) => true,
            _ => false,
        }
    }
}

/// True iff `ty` is the primitive `float` (bare `Type::Named("float")`). Used by the compiler and the
/// checker to drive one-way int→float coercion at value-definition boundaries (`let x: float = 3`,
/// float params, float returns, float struct fields). A generic param typed `T`, a `Qualified`/`Generic`
/// type, or any non-`float` `Named` is NOT float — so no coercion fires there (matching the
/// no-generic-widening carve-out). Shared so checker and compiler coerce from the IDENTICAL annotation.
pub fn is_float_ty(ty: &Type) -> bool {
    matches!(ty, Type::Named { name, .. } if name == "float")
}

/// The one definition of "this `for` is a counting loop": a single loop variable (or `_`) over a literal range
/// WITH a start. Returns `(start, end, inclusive)`. The compiler lowers such a loop to counter slots and
/// builds no `Range` value; the desugar walker reads the same answer to record whether a graph builds one.
pub fn counting_range<'a>(
    target: &Pattern,
    iter: &'a Expr,
) -> Option<(&'a Expr, Option<&'a Expr>, bool)> {
    if let ExprKind::Range {
        start: Some(start),
        end,
        inclusive,
    } = &iter.kind
        && target.is_one_slot()
    {
        return Some((start, end.as_deref(), *inclusive));
    }
    None
}

/// True iff `name` is a decimal tuple slot (`t.0`): never a method, field or module member.
pub fn is_tuple_index(name: &str) -> bool {
    name.parse::<usize>().is_ok()
}

// ===== expressions =====

#[derive(Debug, Clone, PartialEq, borsh::BorshSerialize, borsh::BorshDeserialize)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
    /// Equality-neutral identity; see [`NodeId`].
    pub id: NodeId,
}

/// An `@quote:` fragment. `body` is the quoted block: an inline quote (`@quote: expr`) is one
/// `StmtKind::Expr` statement; an indented quote is a statement list (so a nested `fn` — a
/// statement — is how a generated method is quoted). Field/item member quotes need the member
/// grammar and are M2+. Position-typed: whether the quote is an `Expr` quote or a `Member` quote is
/// decided by the macro's return type and the hole position (M2), not by a separate grammar.
#[derive(Debug, Clone, PartialEq, borsh::BorshSerialize, borsh::BorshDeserialize)]
pub struct Quote {
    pub body: Block,
    /// Span of the `@` that opens the quote.
    pub span: Span,
    /// The body as written. `None` when no source text came with the tokens (`parser::parse`) or
    /// the compiler built the quote.
    pub source: Option<SourceText>,
    /// Whether this is an `@quote:`. `false` when the compiler quoted the caller's code, a macro
    /// argument or a field default: the names in it are the caller's. So is what fills a `$` hole in an
    /// argument of a macro call that a macro returned, because that call takes the argument as syntax.
    pub written: bool,
}

impl Expr {
    /// Is this what fills a `$` hole: a quote that the compiler made, or a list of them for a
    /// `$(xs...)`?
    pub fn is_captured(&self) -> bool {
        if let ExprKind::List(xs, _) = &self.kind {
            xs.iter().all(Expr::is_captured)
        } else {
            matches!(&self.kind, ExprKind::Quote(q) if !q.written)
        }
    }
}

/// A first char and the char after the last, in [`SourceText::text`].
pub type TextRange = (u32, u32);

/// A quote body, a macro argument or a field default as written, and where each node inside it
/// sits, so the exact text of any part can be cut out. A [`Span`] cannot give that: it has no end,
/// and `a`, `a.b` and `a.b + c` share one.
#[derive(Debug, Clone, PartialEq, borsh::BorshSerialize, borsh::BorshDeserialize)]
pub struct SourceText {
    /// From the first token to the last, comments between them included. The body of an indented
    /// quote loses the quote's own indentation, except inside a multi-line literal.
    pub text: String,
    /// Each `$` hole, in source order.
    pub holes: Vec<TextRange>,
    /// Each expression, by its id, with the parentheses around it, but not the `if` an `elif`
    /// makes: its text is no expression. An id that no node has, from a rejected reading of a
    /// bracket, may be here too.
    pub nodes: Vec<(NodeId, TextRange)>,
    /// Each statement, by its span: a statement has no id, and no two start at one token.
    pub stmts: Vec<(Span, TextRange)>,
}

/// A `MacroCall` lifted out of the tree by the expander (plan M3): the node's id (so the rewritten
/// tree can replace exactly that node), its name, an owned copy of its arguments, and spans. Owned
/// so a `&mut` walk can hand it back without holding a borrow of the tree.
#[derive(Debug, Clone)]
pub struct MacroCallInfo {
    pub id: NodeId,
    pub name: String,
    pub name_span: Span,
    pub args: Vec<Expr>,
    pub arg_sources: Vec<SourceText>,
    pub span: Span,
}

/// One piece of an interpolated string literal ([`ExprKind::Interp`]): either literal text or a
/// `{expr}` / `{expr:spec}` fragment (the format spec is parsed at compile time; `None` for a bare
/// `{expr}`). The third field holds the spec's nested `{expr}` fields (`{s:<{w}}`, `{x:.{p}f}`), width
/// before precision — the order they evaluate in, after the value. Empty without a nested field.
/// Built by the parser (`Parser::interp_chunks`) from the holes the lexer found.
#[derive(Debug, Clone, PartialEq, borsh::BorshSerialize, borsh::BorshDeserialize)]
pub enum Chunk {
    Lit(String),
    Expr(Expr, Option<crate::fmtspec::FormatSpec>, Vec<Expr>),
}

/// Which form of `recover:` the parser read. The parser decides it once; no later phase re-derives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, borsh::BorshSerialize, borsh::BorshDeserialize)]
pub enum RecoverForm {
    /// `recover: expr` on one line: an ordinary expression of type `T!`.
    Inline,
    /// `recover:` + an indented block: no tail value, type `!`.
    Block,
}

/// A closure body: one expression (implicit return), or an indented statement block (a declared
/// return type; `return` leaves the closure). One type decides the form; no second flag.
#[derive(Debug, Clone, PartialEq, borsh::BorshSerialize, borsh::BorshDeserialize)]
pub enum ClosureBody {
    Expr(Box<Expr>),
    Block(Block),
}

#[derive(Debug, Clone, PartialEq, borsh::BorshSerialize, borsh::BorshDeserialize)]
pub enum ExprKind {
    Int(i64),
    Float(f64),
    /// A string literal with no hole: its final text, escapes resolved and `{{` / `}}` folded.
    /// A literal with a hole is [`ExprKind::Interp`]. Nothing interpolates a `Str` later, so a
    /// synthesized `Str` that holds a brace is literal text.
    Str(String),
    /// An interpolated string literal, split into literal/expression [`Chunk`]s. **Produced by the
    /// parser** from the holes the lexer found, so every fragment is an ordinary AST child from
    /// the start: `desugar` normalizes call arguments inside a fragment like anywhere else
    /// (`docs/contributing/gaps.md` §W7-24), and no later walker re-parses text.
    Interp(Vec<Chunk>),
    /// `b"..."` — a byte-string literal: the resolved raw bytes. No interpolation (unlike `Str`).
    Bytes(Vec<u8>),
    /// `r"..."` / `r"""..."""` — a raw-string literal: verbatim contents. NO interpolation (braces
    /// are literal) and NO escapes (`\n` is backslash-n). Its type is plain `str`; a distinct
    /// variant only so the runtime bypasses the `{expr}` interpolation pass entirely (correct by construction).
    RawStr(String),
    Bool(bool),
    /// `None` — the absent value. A keyword, so no binding can change what it means.
    NoneLit,
    /// `fn(): pass` — the no-op closure body. Produced ONLY by `Parser::parse_closure`; `pass`
    /// stays statement-only everywhere else (`StmtKind::Pass`). Types as `Ty::Nil`, lowers to
    /// `Op::Nil` — a leaf, byte-identical at runtime to any other nil-valued expression.
    Pass,
    /// `@quote: …` — a compile-time quote. The body is parsed with the ordinary statement and
    /// expression grammar (holes become [`ExprKind::Hole`]) but is not resolved or checked as
    /// ordinary code (M1: typed transparently; M2 lowers it to `std.meta` data).
    Quote(Box<Quote>),
    /// One quote hole: `$(expr)`, `$(xs...)` (`spread = true`), or the `$name` sugar. Legal only
    /// inside an `@quote:` body; the parser rejects it elsewhere on the `$`.
    Hole {
        expr: Box<Expr>,
        spread: bool,
    },
    /// `@name(args…)` — a macro call in expression position. Parsed in M1; expanded from M3.
    MacroCall {
        name: String,
        /// Source span of the macro NAME token (after the `@`). Diagnostic-only.
        name_span: Span,
        args: Vec<Expr>,
        /// Each argument as written, in order. Empty when no source text came with the tokens
        /// (`parser::parse`).
        arg_sources: Vec<SourceText>,
    },
    Ident(String),
    /// `[a, b, c]` — plus the node's ORIGIN, which is `None` for every list the user wrote and
    /// `Some(callee_key_span)` for the ONE synthesized list in the compiler: the variadic argument
    /// pack `checker::Checker::bind_call` collapses a call's surplus positionals into
    /// (`src/desugar/mod.rs`, the `is_variadic` arm).
    ///
    /// That second component is a TABLE KEY component, not decoration. The pack carries the CALL's
    /// span because it has no source text of its own, and every link of a postfix chain shares the
    /// primary expression's span (`parse_postfix`), so a pack and another node of the same chain can
    /// share one span-keyed table slot. Two packs in one chain alias the same way.
    ///
    /// The repo's rule for this failure class (`docs/contributing/gaps.md` M24-6, W7-49, W7-43) is **make the
    /// coordinate real, never re-anchor a span** — re-spanning the pack only moves the collision. The
    /// callee's key span is that real coordinate: it is a distinct source token per link of a
    /// postfix chain, and it is derived by the SAME `checker::witness_key_span`
    /// `WitnessKey`/`CarrierKey` already use, so it inherits their derivation rather than adding one.
    List(Vec<Expr>, Option<Span>),
    /// `(a, b, …)` — a tuple literal (always ≥2 elements).
    Tuple(Vec<Expr>),
    /// `{k: v, …}` — insertion-ordered map literal. Each pair is `(key, value)`.
    Map(Vec<(Expr, Expr)>),
    /// `{a, b, c}` — set literal (≥1 element; empty `{}` is a map, empty set is `set()`).
    Set(Vec<Expr>),
    /// A comprehension: `[elem for vars in iter if guard …]` (list), `{elem for …}` (set), or
    /// `{key: elem for …}` (map). One or more `for` clauses (cartesian/nested iteration — first
    /// clause outermost, later clauses see earlier clauses' bindings), each with zero or more
    /// trailing `if` guards. `key` is `Some` only for the map form. Evaluates by nesting the clauses
    /// (like nested `for` loops), binding each clause's `vars`, and collecting `elem` (skipping rows
    /// where any guard is false) into a fresh list / set / map.
    Comprehension {
        kind: CompKind,
        key: Option<Box<Expr>>,
        elem: Box<Expr>,
        clauses: Vec<CompClause>,
    },
    Unary {
        op: UnaryOp,
        expr: Box<Expr>,
    },
    Binary {
        op: BinaryOp,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
    /// A Python-style chained comparison (`a < b <= c`, TICKET-077): `operands.len() ==
    /// ops.len() + 1` and `ops.len() >= 2` (a single comparison stays `Binary`). Means
    /// `operands[0] ops[0] operands[1] and operands[1] ops[1] operands[2] and ...`, with each
    /// interior operand evaluated exactly once.
    Compare {
        operands: Vec<Expr>,
        ops: Vec<BinaryOp>,
    },
    /// A range VALUE of the prelude struct `Range` (TICKET-253): `a..b`, `a..=b` (`inclusive`), `..b`,
    /// `a..` and `..` (an omitted bound is `None`). The literal has no step; `.by(step)` sets one.
    Range {
        start: Option<Box<Expr>>,
        end: Option<Box<Expr>>,
        inclusive: bool,
    },
    /// `callee(args…)`, optionally with explicit call-site type arguments `callee[T, …](args…)`.
    /// `type_args` is empty for an ordinary call; non-empty only for `name[Types](…)` where `name`
    /// is a (generic) function / struct / enum-variant constructor. Type-erased at runtime — the
    /// engines ignore `type_args`; only the checker consumes them (to pin inference).
    Call {
        callee: Box<Expr>,
        args: Vec<Expr>,
        /// Call-site named arguments (`f(x=1)`), parsed alongside positional `args`. The desugar pass
        /// (run in `resolver::build_graph`) resolves these against the callee's params, producing a
        /// fully positional `args` list and clearing `named`. So the checker and the compiler only
        /// ever see `named` empty — they read `args` and ignore this field.
        named: Vec<(String, Expr)>,
        type_args: Vec<Type>,
        /// The expression reading of a one-arg `head[X](args)` on a bare-name or member callee,
        /// kept so the checker can choose index-then-call (`Resolution::IndexCall`) when the head
        /// denotes data. `None` everywhere else. Every walker that visits `args` visits this too.
        bracket: Option<Box<Expr>>,
    },
    /// `obj.name`
    Field {
        obj: Box<Expr>,
        name: String,
        /// Source span of the field NAME token (`name`), distinct from the node's `span` which (like
        /// every postfix expr) inherits the receiver's start. LSP hover keys field-name hovers on
        /// this position, and the compiler keys a `from` overload pick on it
        /// (`WitnessTable.overload_calls`, read by `Compiler::overload_pick`).
        name_span: Span,
    },
    /// `head[X…]`: one bracket node carrying both readings (TICKET-222). `index` is the bracket read
    /// by `parse_subscript`'s expression grammar (`None` when it is not one expression, as in
    /// `g[fn(int) -> int]` or `pair[int, str]`); `types` is the bracket read by `parse_type` (empty
    /// when it is not a type list, and always empty unless `obj` is an `Ident` or a non-tuple
    /// `Field`). At least one is present; `xs[i]` carries both. The parser fills every reading that
    /// parses and never chooses: the checker picks from the head (type application when the head
    /// names a generic item or a type, else the index). Read the type reading through
    /// [`type_application`].
    Index {
        obj: Box<Expr>,
        index: Option<Box<Expr>>,
        types: Vec<Type>,
    },
    /// postfix `expr?` — error propagation.
    Try(Box<Expr>),
    /// Optional chaining `obj?.name` (field) or `obj?.name(args)` (method). `obj` is an `Option[T]`:
    /// `None` short-circuits to `None`, `Some(v)` applies the access to `v` and re-wraps in `Some`.
    /// A **carrier** node produced by the parser that SURVIVES desugar (W7-43): the lowering depends
    /// on the operand's TYPE, so the checker picks it (`checker::infer_opt_chain`), records the
    /// choice in a `CarrierTable` keyed on `name_span`, and the compiler clone-lowers with the same
    /// `desugar::lower_carrier_*` function. On a `Result` operand `?.` means `?` then `.`, i.e. it is
    /// byte-identical to the spaced spelling `obj? .name`.
    OptChain {
        obj: Box<Expr>,
        name: String,
        /// The `?.`-following name token's TRUE span — the ONLY per-link source position a chain has.
        /// `parse_postfix` takes `let span = e.span;` ONCE before the postfix match
        /// (`parser::parse_postfix`), so every link of `a?.b?.c` shares the primary's span and cannot
        /// key a per-link side table; the name token is a distinct source node per link. Mirrors
        /// [`ExprKind::Field`]'s `name_span`.
        name_span: Span,
        /// `Some(args)` ⇒ method call `obj?.name(args)`; `None` ⇒ field access `obj?.name`.
        call: Option<OptCall>,
    },
    /// Null-coalescing `lhs ?? rhs`. `lhs` is an `Option[T]` or a `Result[T, E]`: `Some(v)`/`Ok(v)`
    /// ⇒ `v`, `None`/`Err(_)` ⇒ `rhs` (the `Result` form discards the error, like Rust's
    /// `unwrap_or`). A **carrier** node that survives desugar (W7-43) and is lowered to a `Match` by
    /// the checker and the compiler via `desugar::lower_carrier_option` or
    /// `desugar::lower_carrier_result_coalesce`.
    NullCoalesce {
        lhs: Box<Expr>,
        rhs: Box<Expr>,
        /// The `??` token's own span — the carrier's `CarrierKey` coordinate. NEVER use
        /// `Expr::span` for this: `parse_bp` reuses `lhs.span` for every infix node and `(e)`
        /// grouping keeps the inner span, so in `(a ?? b) ?? c` both `NullCoalesce` nodes share
        /// `a`'s `Expr::span` and one key would collide two different carrier modes.
        op_span: Span,
    },
    /// `fn(params) [-> ret]: body` — an anonymous function. The body is one expression or an
    /// indented statement block (see [`ClosureBody`]).
    Closure {
        params: Vec<Param>,
        ret: Option<Type>,
        body: ClosureBody,
    },
    /// Expression-position `match` (`x := match s:` with `pattern: expr` arms). Distinct from the
    /// statement form (`StmtKind::Match`, block arms): every arm body is a single value-expression
    /// and the whole `match` evaluates to the chosen arm's value.
    Match {
        scrutinee: Box<Expr>,
        arms: Vec<MatchExprArm>,
    },
    /// Expression-position `if` (`if c: a else: b`) — inline, `else` mandatory; evaluates to the
    /// taken branch's value. Distinct from the statement form (`StmtKind::If`, block bodies).
    IfElse {
        cond: Box<Expr>,
        then: Box<Expr>,
        els: Box<Expr>,
    },
    /// `recover:` — a panic-recovery boundary. Runs the body; any runtime fault occurring
    /// transitively beneath it is caught and converted to `Err(Error)`. The [`RecoverForm`] says what
    /// the success side holds: the inline form `recover: expr` wraps the expression in `Ok` (type
    /// `T!`); the block form has no tail value (type `!`).
    Recover(Block, RecoverForm),
    /// `value else e: <block>` — the `else` guard (design D4). Evaluates to the present / success
    /// payload of `value`; on an absent or error `value` the block runs, with the error bound to
    /// `err` when named, and must leave (the checker proves it). Built by the parser only as the
    /// whole value of a `let` or of an expression statement.
    ElseGuard {
        value: Box<Expr>,
        err: Option<(String, Span)>,
        body: Block,
    },
}

/// closure (a closure is its own frame). The blocks' own statements are not walked; see
/// [`stmt_blocks`].
fn expr_recover_blocks<'a>(e: &'a Expr, out: &mut Vec<&'a Block>) {
    let mut go = |x: &'a Expr| expr_recover_blocks(x, out);
    match &e.kind {
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Str(_)
        | ExprKind::Bytes(_)
        | ExprKind::RawStr(_)
        | ExprKind::Bool(_)
        | ExprKind::NoneLit
        | ExprKind::Pass
        | ExprKind::Ident(_) => {}
        // A hole's inner expression and a macro call's arguments are ordinary children. A quote
        // body is DATA (it is not evaluated here), so it contributes no `recover:` block.
        ExprKind::Hole { expr, .. } => expr_recover_blocks(expr, out),
        ExprKind::MacroCall { args, .. } => args.iter().for_each(go),
        ExprKind::Quote(_) => {}
        // An interpolation fragment is an ordinary expression, so walk it like any other child.
        // (No fragment can currently hold a `recover:` — the first `:` at hole depth starts the
        // spec — so this arm is a structural completeness guard, not a live path.)
        ExprKind::Interp(chunks) => chunks.iter().for_each(|c| {
            if let Chunk::Expr(e, _, fields) = c {
                expr_recover_blocks(e, out);
                fields.iter().for_each(|f| expr_recover_blocks(f, out));
            }
        }),
        ExprKind::List(es, _) | ExprKind::Tuple(es) | ExprKind::Set(es) => es.iter().for_each(go),
        ExprKind::Map(pairs) => pairs.iter().for_each(|(k, v)| {
            expr_recover_blocks(k, out);
            expr_recover_blocks(v, out);
        }),
        ExprKind::Comprehension {
            key, elem, clauses, ..
        } => {
            if let Some(k) = key {
                expr_recover_blocks(k, out);
            }
            expr_recover_blocks(elem, out);
            for clause in clauses {
                expr_recover_blocks(&clause.iter, out);
                for g in &clause.guards {
                    expr_recover_blocks(g, out);
                }
            }
        }
        ExprKind::Unary { expr, .. } => go(expr),
        ExprKind::Binary { lhs, rhs, .. } | ExprKind::NullCoalesce { lhs, rhs, .. } => {
            go(lhs);
            go(rhs);
        }
        ExprKind::Compare { operands, .. } => {
            for o in operands {
                go(o);
            }
        }
        ExprKind::Range { start, end, .. } => {
            if let Some(start) = start {
                go(start);
            }
            if let Some(end) = end {
                go(end);
            }
        }
        ExprKind::Call {
            callee,
            args,
            named,
            bracket,
            ..
        } => {
            go(callee);
            args.iter().for_each(&mut go);
            bracket.iter().for_each(|b| go(b));
            named.iter().for_each(|(_, v)| expr_recover_blocks(v, out));
        }
        ExprKind::Field { obj, .. } | ExprKind::Try(obj) => go(obj),
        ExprKind::Index { obj, index, .. } => {
            go(obj);
            index.iter().for_each(|i| go(i));
        }
        ExprKind::OptChain { obj, call, .. } => {
            go(obj);
            if let Some(c) = call {
                c.args.iter().for_each(&mut go);
                c.bracket.iter().for_each(|b| go(b));
                c.named
                    .iter()
                    .for_each(|(_, v)| expr_recover_blocks(v, out));
            }
        }
        // A closure is its own scope: a `yield`/restricted statement inside it belongs to the closure
        // (which can never be a generator), not the enclosing function. Do not descend.
        ExprKind::Closure { .. } => {}
        ExprKind::Match { scrutinee, arms } => {
            go(scrutinee);
            for a in arms {
                if let Some(g) = &a.guard {
                    expr_recover_blocks(g, out);
                }
                expr_recover_blocks(&a.body, out);
            }
        }
        ExprKind::IfElse { cond, then, els } => {
            go(cond);
            go(then);
            go(els);
        }
        // The one block-carrying expression: record it; the caller recurses into its statements.
        ExprKind::Recover(block, _) => out.push(block),
        // The `else` guard carries a block too: its statements run in this frame, so a
        // statement-level walk must see them exactly as it sees a `recover:` block's.
        ExprKind::ElseGuard { value, body, .. } => {
            go(value);
            out.push(body);
        }
    }
}

/// Every block a statement holds in its own frame: its sub-blocks, and each `recover:` or `else:`
/// block in the expressions it holds directly. Not a nested declaration's bodies (a `fn`, a type's
/// methods): those are frames of their own. The blocks' own statements are not walked; a caller
/// recurses into them.
pub fn stmt_blocks<'a>(s: &'a Stmt, out: &mut Vec<&'a Block>) {
    match &s.kind {
        StmtKind::Let { value, .. } => expr_recover_blocks(value, out),
        StmtKind::Assign { target, value, .. } => {
            expr_recover_blocks(target, out);
            expr_recover_blocks(value, out);
        }
        StmtKind::Expr(e) | StmtKind::Yield(e) | StmtKind::Return(Some(e)) => {
            expr_recover_blocks(e, out)
        }
        StmtKind::Assert { cond, msg } => {
            expr_recover_blocks(cond, out);
            if let Some(m) = msg {
                expr_recover_blocks(m, out);
            }
        }
        StmtKind::If {
            branches,
            else_block,
        } => {
            for (c, b) in branches {
                expr_recover_blocks(c, out);
                out.push(b);
            }
            if let Some(b) = else_block {
                out.push(b);
            }
        }
        StmtKind::For { iter, body, .. } => {
            expr_recover_blocks(iter, out);
            out.push(body);
        }
        StmtKind::While { cond, body } => {
            expr_recover_blocks(cond, out);
            out.push(body);
        }
        StmtKind::Match { scrutinee, arms } => {
            expr_recover_blocks(scrutinee, out);
            for a in arms {
                if let Some(g) = &a.guard {
                    expr_recover_blocks(g, out);
                }
                out.push(&a.body);
            }
        }
        StmtKind::Defer(DeferTarget::Call(e)) | StmtKind::Spawn(SpawnTarget::Call(e)) => {
            expr_recover_blocks(e, out)
        }
        StmtKind::Defer(DeferTarget::Block(b))
        | StmtKind::Spawn(SpawnTarget::Block(b))
        | StmtKind::Parallel { body: b } => out.push(b),
        StmtKind::Wait { arms, else_block } => {
            for a in arms {
                if let Some(g) = &a.guard {
                    expr_recover_blocks(g, out);
                }
                match &a.kind {
                    WaitArmKind::Recv { chan, .. } => expr_recover_blocks(chan, out),
                    WaitArmKind::Send { chan, value } => {
                        expr_recover_blocks(chan, out);
                        expr_recover_blocks(value, out);
                    }
                }
                out.push(&a.body);
            }
            if let Some(b) = else_block {
                out.push(b);
            }
        }
        StmtKind::Return(None)
        | StmtKind::Fn(_)
        | StmtKind::Struct { .. }
        | StmtKind::Protocol { .. }
        | StmtKind::Enum { .. }
        | StmtKind::TypeAlias { .. }
        | StmtKind::Break
        | StmtKind::Continue
        | StmtKind::Pass
        | StmtKind::Import(_)
        | StmtKind::Extern { .. }
        | StmtKind::Native(_)
        | StmtKind::NativeStruct { .. }
        | StmtKind::NativeEnum { .. }
        | StmtKind::NativeType { .. } => {}
    }
}

/// A parser-assigned identity for one AST node that carries a checker->compiler fact (TICKET-180).
///
/// A `Span` is not an identity: a spliced default, a re-lexed fragment and a chained postfix link
/// share spans (`docs/contributing/lessons.md`, span-keyed aliasing). Every `Expr`, `Pattern::Variant` and
/// `Pattern::Ident` gets a fresh id from the parser or from desugar; side tables key on the raw
/// `u32`. EQUALITY-NEUTRAL, like `Import`'s spans: parser tests compare whole trees, so two parses
/// of the same text must still compare equal.
#[derive(Debug, Clone, Copy, Default)]
pub struct NodeId(pub u32);

impl PartialEq for NodeId {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

/// The id block a `?.` or `??` carrier reserves; see [`NodeId::fresh_block`].
pub const CARRIER_IDS: u32 = 12;

static NEXT_NODE_ID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);

impl NodeId {
    /// The id of a node the COMPILER synthesizes. It never keys a table; `Compiler::resolution`
    /// answers it from the node's shape.
    pub const SYNTH: NodeId = NodeId(0);

    pub fn fresh() -> NodeId {
        NodeId::fresh_block(1)
    }

    /// A fresh id followed by `n - 1` reserved ones. A carrier (`?.`, `??`) takes a block of
    /// [`CARRIER_IDS`]: the checker and the compiler each lower it with `desugar::lower_carrier_*`,
    /// and both lowerings number their synthesized nodes from the carrier's id
    /// ([`NodeId::carrier_child`]), so both read the same entries.
    pub fn fresh_block(n: u32) -> NodeId {
        NodeId(NEXT_NODE_ID.fetch_add(n, std::sync::atomic::Ordering::Relaxed))
    }

    /// The `k`th synthesized node of the carrier whose id is `self` (`1 <= k < CARRIER_IDS`).
    pub fn carrier_child(self, k: u32) -> NodeId {
        debug_assert!(
            (1..CARRIER_IDS).contains(&k),
            "carrier child {k} out of its block"
        );
        NodeId(self.0 + k)
    }
}

/// THE one owner of "is this name the blank identifier `_`". `_` binds nothing at every binding
/// site (a pattern, a target, a wait arm, an `else` guard's error binder) and is never a value;
/// every reader of that fact calls this, never compares with `"_"` itself.
pub fn is_blank_name(name: &str) -> bool {
    name == "_"
}

impl Expr {
    /// The blank identifier `_` as a plain-`=` assignment target (TICKET-142): evaluate and discard,
    /// never a variable. The one test for it, whether the target stands alone (`_ = e`) or is one
    /// element of a tuple target (`a, _ = t`).
    pub fn is_blank(&self) -> bool {
        matches!(&self.kind, ExprKind::Ident(n) if is_blank_name(n))
    }

    /// A parser- or desugar-built node with a fresh id.
    pub fn new(kind: ExprKind, span: Span) -> Expr {
        Expr {
            kind,
            span,
            id: NodeId::fresh(),
        }
    }

    /// A compiler-synthesized node ([`NodeId::SYNTH`]). Never use it before the checker runs.
    pub fn synthetic(kind: ExprKind, span: Span) -> Expr {
        Expr {
            kind,
            span,
            id: NodeId::SYNTH,
        }
    }
}

/// Every node id in a statement list, expression or pattern, with the node's span. One walker
/// serves renumbering and the uniqueness check, so they cannot disagree about which nodes exist.
fn ids_in_block(b: &mut [Stmt], f: &mut dyn FnMut(&mut NodeId, Span, u32)) {
    for s in b {
        ids_in_stmt(s, f);
    }
}

fn ids_in_params(ps: &mut [Param], f: &mut dyn FnMut(&mut NodeId, Span, u32)) {
    for p in ps {
        if let Some(d) = &mut p.default {
            ids_in_expr(d, f);
        }
    }
}

fn ids_in_fn(d: &mut FnDecl, f: &mut dyn FnMut(&mut NodeId, Span, u32)) {
    ids_in_params(&mut d.params, f);
    ids_in_block(&mut d.body, f);
}

fn ids_in_stmt(s: &mut Stmt, f: &mut dyn FnMut(&mut NodeId, Span, u32)) {
    match &mut s.kind {
        StmtKind::Let { value, .. } => ids_in_expr(value, f),
        StmtKind::Assign { target, value, .. } => {
            ids_in_expr(target, f);
            ids_in_expr(value, f);
        }
        StmtKind::Fn(d) => ids_in_fn(d, f),
        StmtKind::Struct {
            fields, methods, ..
        } => {
            for fl in fields {
                if let Some(d) = &mut fl.default {
                    ids_in_expr(d, f);
                }
            }
            for m in methods {
                ids_in_fn(m, f);
            }
        }
        StmtKind::Enum { methods, .. } => {
            for m in methods {
                ids_in_fn(m, f);
            }
        }
        StmtKind::NativeStruct {
            fields,
            bodied_methods,
            methods,
            ..
        } => {
            for fl in fields {
                if let Some(d) = &mut fl.default {
                    ids_in_expr(d, f);
                }
            }
            for m in methods {
                ids_in_params(&mut m.params, f);
            }
            for m in bodied_methods {
                ids_in_fn(m, f);
            }
        }
        StmtKind::NativeEnum {
            methods,
            bodied_methods,
            ..
        } => {
            for m in methods {
                ids_in_params(&mut m.params, f);
            }
            for m in bodied_methods {
                ids_in_fn(m, f);
            }
        }
        StmtKind::Native(d) => ids_in_params(&mut d.params, f),
        StmtKind::Extern { fns, .. } => {
            for x in fns {
                ids_in_params(&mut x.params, f);
            }
        }
        StmtKind::Protocol { methods, .. } => {
            for m in methods {
                ids_in_params(&mut m.params, f);
                if let Some(body) = &mut m.body {
                    ids_in_block(body, f);
                }
            }
        }
        StmtKind::If {
            branches,
            else_block,
        } => {
            for (c, b) in branches {
                ids_in_expr(c, f);
                ids_in_block(b, f);
            }
            if let Some(b) = else_block {
                ids_in_block(b, f);
            }
        }
        StmtKind::For { iter, body, .. } => {
            ids_in_expr(iter, f);
            ids_in_block(body, f);
        }
        StmtKind::While { cond, body } => {
            ids_in_expr(cond, f);
            ids_in_block(body, f);
        }
        StmtKind::Match { scrutinee, arms } => {
            ids_in_expr(scrutinee, f);
            for a in arms {
                ids_in_pattern(&mut a.pattern, f);
                if let Some(g) = &mut a.guard {
                    ids_in_expr(g, f);
                }
                ids_in_block(&mut a.body, f);
            }
        }
        StmtKind::Return(e) => {
            if let Some(e) = e {
                ids_in_expr(e, f);
            }
        }
        StmtKind::Yield(e) | StmtKind::Expr(e) => ids_in_expr(e, f),
        StmtKind::Defer(DeferTarget::Call(e)) | StmtKind::Spawn(SpawnTarget::Call(e)) => {
            ids_in_expr(e, f)
        }
        StmtKind::Defer(DeferTarget::Block(b))
        | StmtKind::Spawn(SpawnTarget::Block(b))
        | StmtKind::Parallel { body: b } => ids_in_block(b, f),
        StmtKind::Wait { arms, else_block } => {
            for a in arms {
                if let Some(g) = &mut a.guard {
                    ids_in_expr(g, f);
                }
                match &mut a.kind {
                    WaitArmKind::Recv { chan, .. } => ids_in_expr(chan, f),
                    WaitArmKind::Send { chan, value } => {
                        ids_in_expr(chan, f);
                        ids_in_expr(value, f);
                    }
                }
                ids_in_block(&mut a.body, f);
            }
            if let Some(b) = else_block {
                ids_in_block(b, f);
            }
        }
        StmtKind::Assert { cond, msg } => {
            ids_in_expr(cond, f);
            if let Some(m) = msg {
                ids_in_expr(m, f);
            }
        }
        StmtKind::TypeAlias { .. }
        | StmtKind::Break
        | StmtKind::Continue
        | StmtKind::Pass
        | StmtKind::NativeType { .. }
        | StmtKind::Import(_) => {}
    }
}

fn ids_in_pattern(p: &mut Pattern, f: &mut dyn FnMut(&mut NodeId, Span, u32)) {
    match p {
        Pattern::Ident(_, span, id) => f(id, *span, 1),
        Pattern::Variant { bindings, id, .. } => {
            f(id, Span::default(), 1);
            for b in bindings {
                ids_in_pattern(b, f);
            }
        }
        Pattern::Tuple(ps) | Pattern::Or(ps) => {
            for b in ps {
                ids_in_pattern(b, f);
            }
        }
        Pattern::Carrier { inner, id, .. } => {
            f(id, Span::default(), 1);
            ids_in_pattern(inner, f);
        }
        Pattern::Literal(_) | Pattern::Range { .. } | Pattern::Wildcard => {}
    }
}

/// How many ids a node of this kind holds: a carrier reserves a block for its lowering.
pub fn id_width(kind: &ExprKind) -> u32 {
    match kind {
        ExprKind::OptChain { .. } | ExprKind::NullCoalesce { .. } => CARRIER_IDS,
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Str(_)
        | ExprKind::Interp(_)
        | ExprKind::Bytes(_)
        | ExprKind::RawStr(_)
        | ExprKind::Bool(_)
        | ExprKind::NoneLit
        | ExprKind::Pass
        | ExprKind::Quote(_)
        | ExprKind::Hole { .. }
        | ExprKind::MacroCall { .. }
        | ExprKind::Ident(_)
        | ExprKind::List(..)
        | ExprKind::Tuple(_)
        | ExprKind::Map(_)
        | ExprKind::Set(_)
        | ExprKind::Comprehension { .. }
        | ExprKind::Unary { .. }
        | ExprKind::Binary { .. }
        | ExprKind::Compare { .. }
        | ExprKind::Range { .. }
        | ExprKind::Call { .. }
        | ExprKind::Field { .. }
        | ExprKind::Index { .. }
        | ExprKind::Try(_)
        | ExprKind::Closure { .. }
        | ExprKind::Match { .. }
        | ExprKind::IfElse { .. }
        | ExprKind::Recover(..)
        | ExprKind::ElseGuard { .. } => 1,
    }
}

fn ids_in_expr(e: &mut Expr, f: &mut dyn FnMut(&mut NodeId, Span, u32)) {
    f(&mut e.id, e.span, id_width(&e.kind));
    let go = |x: &mut Expr, f: &mut dyn FnMut(&mut NodeId, Span, u32)| ids_in_expr(x, f);
    match &mut e.kind {
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Str(_)
        | ExprKind::Bytes(_)
        | ExprKind::RawStr(_)
        | ExprKind::Bool(_)
        | ExprKind::NoneLit
        | ExprKind::Pass
        | ExprKind::Ident(_) => {}
        ExprKind::Hole { expr, .. } => go(expr, f),
        ExprKind::MacroCall { args, .. } => {
            for a in args {
                go(a, f);
            }
        }
        ExprKind::Quote(q) => ids_in_block(&mut q.body, f),
        ExprKind::Interp(chunks) => {
            for c in chunks {
                if let Chunk::Expr(x, _, nested) = c {
                    go(x, f);
                    for n in nested {
                        go(n, f);
                    }
                }
            }
        }
        ExprKind::List(xs, _) | ExprKind::Tuple(xs) | ExprKind::Set(xs) => {
            for x in xs {
                go(x, f);
            }
        }
        ExprKind::Compare { operands, .. } => {
            for x in operands {
                go(x, f);
            }
        }
        ExprKind::Map(kvs) => {
            for (k, v) in kvs {
                go(k, f);
                go(v, f);
            }
        }
        ExprKind::Comprehension {
            key, elem, clauses, ..
        } => {
            for c in clauses {
                go(&mut c.iter, f);
                for g in &mut c.guards {
                    go(g, f);
                }
            }
            if let Some(k) = key {
                go(k, f);
            }
            go(elem, f);
        }
        ExprKind::Unary { expr, .. } => go(expr, f),
        ExprKind::Binary { lhs, rhs, .. } | ExprKind::NullCoalesce { lhs, rhs, .. } => {
            go(lhs, f);
            go(rhs, f);
        }
        ExprKind::Range { start, end, .. } => {
            if let Some(start) = start {
                go(start, f);
            }
            if let Some(end) = end {
                go(end, f);
            }
        }
        ExprKind::Call {
            callee,
            args,
            named,
            bracket,
            ..
        } => {
            go(callee, f);
            for a in args {
                go(a, f);
            }
            if let Some(b) = bracket {
                go(b, f);
            }
            for (_, a) in named {
                go(a, f);
            }
        }
        ExprKind::Field { obj, .. } | ExprKind::Try(obj) => go(obj, f),
        ExprKind::Index { obj, index, .. } => {
            go(obj, f);
            if let Some(i) = index {
                go(i, f);
            }
        }
        ExprKind::OptChain { obj, call, .. } => {
            go(obj, f);
            if let Some(c) = call {
                for a in &mut c.args {
                    go(a, f);
                }
                if let Some(b) = &mut c.bracket {
                    go(b, f);
                }
                for (_, a) in &mut c.named {
                    go(a, f);
                }
            }
        }
        ExprKind::Closure { params, body, .. } => {
            ids_in_params(params, f);
            match body {
                ClosureBody::Expr(body) => go(body, f),
                ClosureBody::Block(block) => ids_in_block(block, f),
            }
        }
        ExprKind::Match { scrutinee, arms } => {
            go(scrutinee, f);
            for a in arms {
                ids_in_pattern(&mut a.pattern, f);
                if let Some(g) = &mut a.guard {
                    go(g, f);
                }
                go(&mut a.body, f);
            }
        }
        ExprKind::IfElse { cond, then, els } => {
            go(cond, f);
            go(then, f);
            go(els, f);
        }
        ExprKind::Recover(b, _) => ids_in_block(b, f),
        ExprKind::ElseGuard { value, body, .. } => {
            go(value, f);
            ids_in_block(body, f);
        }
    }
}

/// Give every node of `e` a fresh id: desugar calls it on a subtree it places a second time.
pub fn renumber_expr(e: &mut Expr) {
    ids_in_expr(e, &mut |id, _, w| *id = NodeId::fresh_block(w));
}

/// Mark every node of `body` as compiler-synthesized ([`NodeId::SYNTH`]). The compiler answers a
/// SYNTH node's name from its shape, so a body no checker walked still lowers.
pub fn mark_synth(body: &mut Block) {
    ids_in_block(body, &mut |id, _, _| *id = NodeId::SYNTH);
}

/// [`renumber_expr`] for a pattern.
pub fn renumber_pattern(p: &mut Pattern) {
    ids_in_pattern(p, &mut |id, _, w| *id = NodeId::fresh_block(w));
}

/// Every id that appears on two live nodes of `m`, with the second node's span.
/// [`NodeId::SYNTH`] is ignored. Debug-only callers: it clones the module.
pub fn duplicate_ids(m: &Module) -> Vec<(u32, Span)> {
    let mut seen = std::collections::HashSet::new();
    node_ids(m)
        .into_iter()
        .filter(|(id, _)| *id != NodeId::SYNTH.0 && !seen.insert(*id))
        .collect()
}

/// Every node id in `m` with its node's span, in walk order. Debug and test use: it clones `m`.
pub fn node_ids(m: &Module) -> Vec<(u32, Span)> {
    let mut m = m.clone();
    let mut out = Vec::new();
    ids_in_block(&mut m.stmts, &mut |id, span, _| out.push((id.0, span)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_module(src: &str) -> Module {
        crate::parser::parse(crate::lexer::tokenize(src).expect("lex")).expect("parse")
    }

    /// TICKET-180 — two parses of one text get different ids and still compare equal.
    #[test]
    fn node_ids_are_equality_neutral() {
        let a = parse_module("f(1)\n");
        let b = parse_module("f(1)\n");
        let id = |m: &Module| match &m.stmts[0].kind {
            StmtKind::Expr(e) => e.id.0,
            _ => unreachable!(),
        };
        assert_ne!(id(&a), id(&b));
        assert_eq!(a, b);
    }

    fn first_expr(src: &str) -> Expr {
        match parse_module(src).stmts.remove(0).kind {
            StmtKind::Expr(e) => e,
            other => panic!("not an expression statement: {other:?}"),
        }
    }

    /// TICKET-264 — a defaulted keyword-only tail after a variadic is callee-filled; the pack and
    /// a required keyword-only param are not.
    #[test]
    fn min_callable_params_counts_a_defaulted_keyword_only_tail() {
        let min = |src: &str| match parse_module(src).stmts.remove(0).kind {
            StmtKind::Fn(d) => min_callable_params(&d.params, false),
            other => panic!("not a fn: {other:?}"),
        };
        assert_eq!(
            min("fn vk(...xs: int, tail: int = 3) -> int:\n    return 0\n"),
            1
        );
        assert_eq!(
            min("fn dv(a: int, b: int = 10, ...rest: int) -> int:\n    return 0\n"),
            3
        );
        assert_eq!(min("fn rk(...xs: int, t: int) -> int:\n    return 0\n"), 2);
    }

    /// TICKET-251 — a name or a named member heads a type application; a tuple index, a literal,
    /// a call and an index do not.
    #[test]
    fn named_head_is_a_name_or_a_named_member() {
        assert!(first_expr("a\n").kind.is_named_head());
        assert!(first_expr("a.b\n").kind.is_named_head());
        assert!(!first_expr("a.0\n").kind.is_named_head());
        assert!(!first_expr("1\n").kind.is_named_head());
        assert!(!first_expr("f()\n").kind.is_named_head());
        assert!(!first_expr("a[0]\n").kind.is_named_head());
    }

    /// TICKET-251 — the accessors answer `Some` for their own kind and `None` for every other.
    #[test]
    fn accessors_answer_only_their_own_kind() {
        let ident = first_expr("a\n");
        assert_eq!(ident.kind.as_ident().map(String::as_str), Some("a"));
        assert!(first_expr("a.b\n").kind.as_ident().is_none());
        let stmt = parse_module("a\n").stmts.remove(0);
        assert!(stmt.kind.as_expr().is_some());
        let stmt = parse_module("pass\n").stmts.remove(0);
        assert!(stmt.kind.as_expr().is_none());
    }

    /// TICKET-180 — a statement placed twice shares every id of its subtree.
    #[test]
    fn duplicate_ids_reports_a_cloned_subtree() {
        let mut m = parse_module("print(1)\n");
        assert!(duplicate_ids(&m).is_empty());
        m.stmts.push(m.stmts[0].clone());
        // `print(1)` is three nodes: the call, its callee and its argument.
        assert_eq!(duplicate_ids(&m).len(), 3);
    }

    /// TICKET-180 — renumbering the clone clears the duplicates.
    #[test]
    fn renumber_clears_a_duplicate() {
        let mut m = parse_module("match x:\n    ?y: print(y)\n    None: pass\n");
        let mut copy = m.stmts[0].clone();
        match &mut copy.kind {
            StmtKind::Match { scrutinee, arms } => {
                renumber_expr(scrutinee);
                for a in arms {
                    renumber_pattern(&mut a.pattern);
                    for s in &mut a.body {
                        if let StmtKind::Expr(e) = &mut s.kind {
                            renumber_expr(e);
                        }
                    }
                }
            }
            _ => unreachable!(),
        }
        m.stmts.push(copy);
        assert_eq!(duplicate_ids(&m), vec![]);
    }

    /// W12-21 / TICKET-109 — below the depth cap, `chezzi ast` prints exactly the pretty `{:#?}` form.
    #[test]
    fn ast_dump_keeps_the_pretty_form_below_the_depth_cap() {
        let m = parse_module("fn f(x: int) -> int:\n    return x + 1\nprint(f(1))\n");
        let mut out = Vec::new();
        write_dump(&mut out, &m).expect("write to a Vec");
        assert_eq!(String::from_utf8(out).unwrap(), format!("{m:#?}\n"));
    }

    /// W12-21 / TICKET-109 — past the cap it prints the one-line `{:?}` form. A 100-term `and` chain
    /// nests about 200 deep; its `{:#?}` form is 850 KB, its `{:?}` form about 16 KB.
    #[test]
    fn ast_dump_goes_compact_past_the_depth_cap() {
        let m = parse_module(&format!("x := true{}\n", " and true".repeat(99)));
        assert!(
            debug_nesting(&m) > AST_DUMP_MAX_PRETTY_DEPTH,
            "the fixture went shallow"
        );
        let mut out = Vec::new();
        write_dump(&mut out, &m).expect("write to a Vec");
        assert_eq!(String::from_utf8(out).unwrap(), format!("{m:?}\n"));
    }

    /// W12-21 / TICKET-109 — brackets inside a string literal, including after an escaped quote, do
    /// not count toward the nesting depth.
    #[test]
    fn debug_nesting_skips_brackets_inside_strings() {
        let plain = parse_module("print(\"a\")\n");
        let bracketed = parse_module("print(\"\\\"((((((((\")\n");
        assert_eq!(debug_nesting(&bracketed), debug_nesting(&plain));
    }

    /// TICKET-229 (R3b) — a one-segment `import V from X` is a variant import exactly when no
    /// module `X` resolves and `X` is an enum of this file or a name a from-import of it binds.
    #[test]
    fn import_from_an_enum_is_a_variant_import_unless_a_module_resolves() {
        let classify = |src: &str, exists: &dyn Fn(&str) -> bool| {
            let mut m = parse_module(src);
            classify_variant_imports(&mut m, exists);
            m.stmts
                .iter()
                .filter_map(|s| match &s.kind {
                    StmtKind::Import(Import::Variants {
                        enum_name, names, ..
                    }) => Some(format!("variants {enum_name} {names:?}")),
                    StmtKind::Import(Import::From { path, .. }) => Some(format!("from {path:?}")),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let local = "enum Color:\n    Red\n    Green\nimport Red, Green from Color\n";
        assert_eq!(
            classify(local, &|_| false),
            ["variants Color [(\"Red\", None), (\"Green\", None)]"]
        );
        assert_eq!(classify(local, &|x| x == "Color"), ["from [\"Color\"]"]);
        let hop = "import geo from lib\nimport Point from geo\n";
        assert_eq!(
            classify(hop, &|_| false),
            ["from [\"lib\"]", "variants geo [(\"Point\", None)]"]
        );
        assert_eq!(
            classify(hop, &|x| x == "geo"),
            ["from [\"lib\"]", "from [\"geo\"]"]
        );
        assert_eq!(
            classify("import Red from color_mod\n", &|_| false),
            ["from [\"color_mod\"]"]
        );
        // A dotted path is always a module, even when its last segment is a local enum.
        assert_eq!(
            classify("enum Color:\n    Red\nimport Red from lib.Color\n", &|_| {
                false
            }),
            ["from [\"lib\", \"Color\"]"]
        );
    }
}
