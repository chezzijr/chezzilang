//! AST: expression-node types that sit beside `ExprKind` (match/if-else arms, comprehension
//! clauses, operators), the type-application reading, and `ExprKind`'s shape predicates (place,
//! named head, bare name). Split from `mod.rs` when the macro surface pushed that file over the
//! 2500-line cap. `super::*` is the parent module.

use super::*;

impl ExprKind {
    /// THE one owner of "is this expression a place `=` can store into" (a name, a field, an index,
    /// or a parenthesized tuple of places, `a, (b.f, c[0]) = t`). The parser admits only places; the
    /// checker and compiler never decide it again. `listed` is true when `e` is a comma list the
    /// statement wrote without outer parentheses (U9: no outer parentheses): a tuple at the top takes
    /// it, a parenthesized top-level tuple `(a, b) = t` does not. A nested tuple always takes parentheses.
    pub fn is_place(&self, listed: bool) -> bool {
        match self {
            ExprKind::Ident(_)
            | ExprKind::Field { .. }
            | ExprKind::Index { index: Some(_), .. } => true,
            ExprKind::Tuple(elems) => listed && elems.iter().all(|el| el.kind.is_place(true)),
            ExprKind::Index { index: None, .. }
            | ExprKind::Int(_)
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
            | ExprKind::List(..)
            | ExprKind::Map(_)
            | ExprKind::Set(_)
            | ExprKind::Comprehension { .. }
            | ExprKind::Unary { .. }
            | ExprKind::Binary { .. }
            | ExprKind::Compare { .. }
            | ExprKind::Range { .. }
            | ExprKind::Call { .. }
            | ExprKind::Try(_)
            | ExprKind::OptChain { .. }
            | ExprKind::NullCoalesce { .. }
            | ExprKind::Closure { .. }
            | ExprKind::Match { .. }
            | ExprKind::IfElse { .. }
            | ExprKind::Recover(..)
            | ExprKind::ElseGuard { .. } => false,
        }
    }

    /// Whether this expression can head a type application `head[T]`: a bare name, or a member
    /// access that is not a tuple index (`a.0`). Every other kind answers `false`.
    pub fn is_named_head(&self) -> bool {
        match self {
            ExprKind::Ident(_) => true,
            ExprKind::Field { name, .. } => !is_tuple_index(name),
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
            | ExprKind::Index { .. }
            | ExprKind::Try(_)
            | ExprKind::OptChain { .. }
            | ExprKind::NullCoalesce { .. }
            | ExprKind::Closure { .. }
            | ExprKind::Match { .. }
            | ExprKind::IfElse { .. }
            | ExprKind::Recover(..)
            | ExprKind::ElseGuard { .. } => false,
        }
    }

    /// The name when this expression is a bare identifier. Every other kind answers `None`.
    pub fn as_ident(&self) -> Option<&String> {
        match self {
            ExprKind::Ident(n) => Some(n),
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
            | ExprKind::OptChain { .. }
            | ExprKind::NullCoalesce { .. }
            | ExprKind::Closure { .. }
            | ExprKind::Match { .. }
            | ExprKind::IfElse { .. }
            | ExprKind::Recover(..)
            | ExprKind::ElseGuard { .. } => None,
        }
    }
}

/// The call part of an optional-chained method call `obj?.name(args)` — see [`ExprKind::OptChain`].
#[derive(Debug, Clone, PartialEq, borsh::BorshSerialize, borsh::BorshDeserialize)]
pub struct OptCall {
    pub args: Vec<Expr>,
    pub named: Vec<(String, Expr)>,
    pub type_args: Vec<Type>,
    /// The one-arg bracket's expression reading, as [`ExprKind::Call`]'s `bracket`
    /// (`r?.fs[k](10)` indexes then calls when `fs` is data, TICKET-210). With no `type_args` the
    /// bracket is no type list (`r?.fs[0](10)`): desugar indexes then calls, as after `.`.
    pub bracket: Option<Box<Expr>>,
}

/// One arm of an expression-position `match`: `pattern [if guard]: value-expr`.
#[derive(Debug, Clone, PartialEq, borsh::BorshSerialize, borsh::BorshDeserialize)]
pub struct MatchExprArm {
    /// Source position of the arm's first pattern token. Diagnostic-only: the checker reports
    /// arm-level pattern errors here. Runtime-inert; never read by desugar/compiler/vm.
    pub span: Span,
    pub pattern: Pattern,
    /// Optional `if <expr>` guard — see [`MatchArm::guard`].
    pub guard: Option<Expr>,
    pub body: Expr,
}

/// Which collection a comprehension builds.
#[derive(Debug, Clone, Copy, PartialEq, borsh::BorshSerialize, borsh::BorshDeserialize)]
pub enum CompKind {
    List,
    Set,
    Map,
}

/// One `for` clause of a comprehension: `for <target> in <iter> [if <guard>]…`. `target` is one binding
/// (or a tuple pattern for `for k, (a, b) in m`). `guards` holds zero or more `if` filters that
/// follow this clause (Python allows an `if` after any clause, and even a chain — all must pass).
/// The clause's `target` names are in scope for every later clause's `iter`/`guards` and for the
/// element/key expressions.
#[derive(Debug, Clone, PartialEq, borsh::BorshSerialize, borsh::BorshDeserialize)]
pub struct CompClause {
    pub target: Pattern,
    pub iter: Box<Expr>,
    pub guards: Vec<Expr>,
}

#[derive(Debug, Clone, Copy, PartialEq, borsh::BorshSerialize, borsh::BorshDeserialize)]
pub enum UnaryOp {
    Neg,    // -x
    Not,    // not x
    ErrVal, // !x -- an error value of the expected `T!E` (TICKET-227)
    Wrap,   // ?x -- a present/success value of the expected `T?` / `T!E` (TICKET-227)
}

#[derive(Debug, Clone, Copy, PartialEq, borsh::BorshSerialize, borsh::BorshDeserialize)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Lt,
    LtEq,
    Gt,
    GtEq,
    Eq,
    NotEq,
    And,
    Or,
    // Bitwise (int-only) — gap #13.
    BitAnd, // &
    BitOr,  // |
    BitXor, // ^
    Shl,    // <<
    Shr,    // >>
    /// `x in xs` — membership test (list/set element, map KEY, str substring). Always yields `bool`.
    In,
}

/// A type application `head[T…]`: the head expression, its type arguments, and the span the
/// arguments' diagnostics anchor on.
pub struct TypeApplication<'a> {
    pub head: &'a Expr,
    pub args: Vec<Type>,
    /// The index reading's span when the bracket has one, else the node's span, so a one-arg
    /// diagnostic keeps its column.
    pub args_span: Span,
}

/// THE one syntactic answer to "is `e` a type application, with which head and type arguments":
/// an `Index` whose bracket parsed as a type list. What the head denotes is the checker's question.
pub fn type_application(e: &Expr) -> Option<TypeApplication<'_>> {
    match &e.kind {
        ExprKind::Index { obj, index, types } if !types.is_empty() => Some(TypeApplication {
            head: obj,
            args: types.clone(),
            args_span: index.as_ref().map_or(e.span, |i| i.span),
        }),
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
        | ExprKind::OptChain { .. }
        | ExprKind::NullCoalesce { .. }
        | ExprKind::Closure { .. }
        | ExprKind::Match { .. }
        | ExprKind::IfElse { .. }
        | ExprKind::Recover(..)
        | ExprKind::ElseGuard { .. } => None,
    }
}
