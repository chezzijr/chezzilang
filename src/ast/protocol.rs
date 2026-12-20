//! AST: protocol declarations — a bound, a type's listed protocol, and one method signature
//! (required when body-less, a default when it carries a body). Split out of `src/ast/mod.rs` to
//! keep that file under its topic cap. `super::*` is the parent module.

use super::*;

/// A single protocol bound on a type parameter. `args` is empty for a bare bound (`Comparable`) and
/// non-empty for a parameterized one (`Iterator[T]` → name `Iterator`, args `[Named("T")]`). Only
/// `Iterator` consumes its args today (element-type recovery); other protocols ignore them.
/// `name` is the SOURCE spelling, bare (`Comparable`) or module-qualified `alias.Name`
/// (`m.Factory`, TICKET-173); the checker re-spells a stored bound to its protocol key (DEC-027).
#[derive(Debug, Clone, PartialEq, borsh::BorshSerialize, borsh::BorshDeserialize)]
pub struct Bound {
    pub name: String,
    pub args: Vec<Type>,
}

/// One entry of a struct's, enum's or native decl's protocol list (`Shape` in `struct Sq(Shape):`):
/// a [`Bound`] and the span of its first name token (the checker's error site, the editor's role).
#[derive(Debug, Clone, PartialEq, borsh::BorshSerialize, borsh::BorshDeserialize)]
pub struct ListedProtocol {
    pub bound: Bound,
    pub span: Span,
}

/// A protocol method signature — like an [`FnDecl`], but its body is optional. `Self` (as
/// `Type::Named("Self")`) inside the params/ret refers to the conforming type. A `Some` body makes
/// the method a DEFAULT: a type that lists the protocol inherits it unless it writes its own method
/// of the same signature. A body-less line is a requirement. A protocol line is never `native`: a
/// default is an ordinary Chezzi body.
#[derive(Debug, Clone, PartialEq, borsh::BorshSerialize, borsh::BorshDeserialize)]
pub struct MethodSig {
    pub name: String,
    /// Attributes on the line(s) above the signature (`@generated_by(m)`). Empty when there are
    /// none.
    pub attrs: Vec<Attr>,
    /// Source span of the method-NAME token. Diagnostic-only (the LSP marks it `function` and a
    /// default's declaration-site hover); runtime-inert, like [`FnDecl::name_span`].
    pub name_span: Span,
    pub params: Vec<Param>,
    pub ret: Option<Type>,
    /// The default body: `None` for a required method, `Some(block)` when the line has a body.
    pub body: Option<Block>,
    /// Parser-set, exactly as on [`FnDecl`]: the body is a single inline expression that returns
    /// implicitly. `false` for a required method.
    pub inline_expr_body: bool,
    /// Parser-set, exactly as on [`FnDecl`]: the body contains a `yield`. `false` for a required
    /// method.
    pub is_generator: bool,
    /// Doc-comment (see `Let::doc`): the contiguous `#` comment run immediately above this protocol
    /// member. Surfaced by `std.meta.Member.doc` and generated docs; runtime-inert.
    pub doc: Option<String>,
}
