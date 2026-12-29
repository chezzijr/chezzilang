//! AST: the spelling facts of a name (the dotted spelling of a path, the private (`$`) names) and of
//! a type (its surface source text).

use super::{Bound, Expr, ExprKind, Type, TypeParam, Variadic};

/// The dotted spelling of a Field chain over an Ident head (`a.b.K` -> `"a.b.K"`); `None` for any
/// other shape, and for an Ident alone.
pub fn dotted_path(e: &Expr) -> Option<String> {
    fn spelling(e: &Expr) -> Option<String> {
        match &e.kind {
            ExprKind::Ident(h) => Some(h.clone()),
            ExprKind::Field { obj, name, .. } => Some(format!("{}.{name}", spelling(obj)?)),
            ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Str(_)
            | ExprKind::Interp(_)
            | ExprKind::Bytes(_)
            | ExprKind::RawStr(_)
            | ExprKind::Bool(_)
            | ExprKind::NoneLit
            | ExprKind::Void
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
            | ExprKind::ElseGuard { .. } => None,
        }
    }
    match &e.kind {
        ExprKind::Field { .. } => spelling(e),
        ExprKind::Ident(_)
        | ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Str(_)
        | ExprKind::Interp(_)
        | ExprKind::Bytes(_)
        | ExprKind::RawStr(_)
        | ExprKind::Bool(_)
        | ExprKind::NoneLit
        | ExprKind::Void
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
        | ExprKind::ElseGuard { .. } => None,
    }
}

/// The SURFACE spelling of a type as the user would write it, so the text parses back to the same
/// shape. The one renderer for every caller that must hand a type to source text: the macro runner's
/// `TypeExpr` view and the `@quote` lowering of a quoted member signature.
pub fn type_source(t: &Type) -> String {
    match t {
        Type::Named { name, .. } => name.clone(),
        Type::Qualified { module, name, args } => {
            let head = format!("{module}.{name}");
            if args.is_empty() {
                head
            } else {
                format!("{head}[{}]", type_list(args))
            }
        }
        // `T?` / `T!` / `T!E` are stored as the private carriers `$Option` / `$Result`; print the
        // surface spelling a user wrote and the parser reads back.
        Type::Generic(head, args, _) if unprivate(head) == "Option" && args.len() == 1 => {
            format!("{}?", postfix_base(&args[0]))
        }
        Type::Generic(head, args, _)
            if unprivate(head) == "Result" && matches!(args.len(), 1 | 2) =>
        {
            let ok = match &args[0] {
                Type::Nil(_) => String::new(),
                ok @ (Type::Named { .. }
                | Type::Qualified { .. }
                | Type::Generic(..)
                | Type::Func { .. }
                | Type::Tuple(_)) => postfix_base(ok),
            };
            format!("{ok}!{}", args.get(1).map(type_source).unwrap_or_default())
        }
        Type::Generic(head, args, _) => format!("{head}[{}]", type_list(args)),
        Type::Func {
            params,
            ret,
            labels,
            variadic,
        } => {
            let mut parts: Vec<String> = params
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    let text = type_source(p);
                    match labels.get(i).and_then(|l| l.as_ref()) {
                        Some(label) => format!("{label}: {text}"),
                        None => text,
                    }
                })
                .collect();
            match variadic {
                Variadic::No => {}
                Variadic::Pack => {
                    if let Some(last) = parts.last_mut() {
                        *last = format!("...{last}");
                    }
                }
                Variadic::C => parts.push("...".to_string()),
            }
            let head = format!("fn({})", parts.join(", "));
            match **ret {
                Type::Nil(_) => head,
                Type::Named { .. }
                | Type::Qualified { .. }
                | Type::Generic(..)
                | Type::Func { .. }
                | Type::Tuple(_) => format!("{head} -> {}", type_source(ret)),
            }
        }
        Type::Tuple(ts) => format!("({})", type_list(ts)),
        Type::Nil(_) => crate::lexer::UNIT.to_string(),
    }
}

/// A type in the operand position of a postfix `?`/`!`: a func or tuple needs parentheses to keep
/// the postfix outside it.
fn postfix_base(t: &Type) -> String {
    match t {
        Type::Func { .. } | Type::Tuple(_) => format!("({})", type_source(t)),
        Type::Named { .. } | Type::Qualified { .. } | Type::Generic(..) | Type::Nil(_) => {
            type_source(t)
        }
    }
}

fn type_list(ts: &[Type]) -> String {
    ts.iter().map(type_source).collect::<Vec<_>>().join(", ")
}

/// A type-parameter declaration as its SOURCE text: `T`, `T: Schema`, `T: Add + Mul`, or a
/// parameterized bound `S: Iterator[T]`. The one renderer for the `where` texts a member view carries
/// (the quote lowering and the `@generated_by` input view both read it).
pub fn type_param_text(t: &TypeParam) -> String {
    if t.bounds.is_empty() {
        return t.name.clone();
    }
    let bounds: Vec<String> = t.bounds.iter().map(bound_text).collect();
    format!("{}: {}", t.name, bounds.join(" + "))
}

/// A protocol bound as its source text: `Schema`, `Iterator[T]`.
pub fn bound_text(b: &Bound) -> String {
    if b.args.is_empty() {
        return b.name.clone();
    }
    let args: Vec<String> = b.args.iter().map(type_source).collect();
    format!("{}[{}]", b.name, args.join(", "))
}

/// The sigil of a private spelling; `$` does not lex.
const PRIVATE_SIGIL: char = '$';

/// The private spelling of a prelude name: `$` + `name`. No source can spell it (`$` does not lex),
/// so only code the compiler writes (desugar) reaches a name bound this way. In a user module the
/// carriers' variants are bound only so (`Checker::seed_carrier_enums_from`): `Some`, `Ok` and `Err`
/// are removed from the language, and a user may declare those names for their own use.
pub fn private_name(name: &str) -> String {
    format!("{PRIVATE_SIGIL}{name}")
}

/// The name a private spelling stands for (`$Option` → `Option`); any other name unchanged.
pub fn unprivate(name: &str) -> &str {
    name.strip_prefix(PRIVATE_SIGIL).unwrap_or(name)
}

/// Whether `name` is one of the compiler's two carrier enums (`Option`, `Result`), whose surface
/// spellings are `T?` and `T!E` and whose bare names are not user syntax.
pub fn is_carrier_enum(name: &str) -> bool {
    matches!(unprivate(name), "Option" | "Result")
}

/// Whether `name` is a private spelling (`$opt12`, `$Option`): only code the compiler writes
/// binds one.
pub fn is_private_name(name: &str) -> bool {
    name.starts_with(PRIVATE_SIGIL)
}

/// The `fn` name of the top-level `test "add" { }`: the words that declare it. No identifier is
/// equal to it, so an `fn add` may stand in the same module.
pub fn test_fn_name(test: &str) -> String {
    format!("{TEST_FN_OPEN}{test}\"")
}

const TEST_FN_OPEN: &str = "test \"";

/// The plain name of a test whose `fn` is called `fn_name`: `add` for [`test_fn_name`]'s
/// `test "add"`. `None` for any other `fn`.
pub fn test_block_name(fn_name: &str) -> Option<&str> {
    fn_name.strip_prefix(TEST_FN_OPEN)?.strip_suffix('"')
}

/// The callee of the call that a nested `test "name" { }` parses to: `$test(name, fn() { … })`.
/// No source can spell it.
pub const NESTED_TEST: &str = "$test";

/// Why no test can have the name `name`. The parser asks for a name written in the source, the VM
/// for one built at run time.
pub fn test_name_error(name: &str) -> Option<&'static str> {
    if name.is_empty() {
        Some("a test name must not be empty")
    } else if name.contains(['\n', '\r']) {
        Some("a test name must be one line")
    } else {
        None
    }
}

/// The error of a second test called `name` at one level, from the checker or at run time.
pub fn repeated_test_name(name: &str) -> String {
    format!("two tests at one level are named \"{name}\": give each test its own name")
}
