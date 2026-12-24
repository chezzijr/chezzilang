//! Compiler: the body of a field-wise derived `hash`/`compare`.
//!
//! The checker decides a derive (`DerivedTable`): a struct that lists the std `Hashable`/`Comparable`
//! and writes no method of its name gets one over its fields. This module turns that decision into
//! the one method text the parser and the ordinary method compiler already handle — no second AST
//! builder. `hash` combines member hashes with `^` (addition would fault on i64 overflow); equal
//! values therefore hash equal, and collisions are allowed. `compare` is lexicographic.
//!
//! The body is marked [`crate::ast::NodeId::SYNTH`]: the checker never walked it, and the compiler
//! answers a SYNTH ident/field from its shape (`Local` / `Member`).

use crate::ast::{FnDecl, Span, StmtKind};
use crate::base::op::CompileError;
use crate::checker::DerivedMethod;

/// Parse the derived method over `fields` into its declaration.
pub(super) fn synthesize(method: DerivedMethod, fields: &[String]) -> Result<FnDecl, CompileError> {
    let src = match method {
        DerivedMethod::Hash => struct_hash(fields),
        DerivedMethod::Compare => struct_compare(fields),
    };
    let (mut module, _) =
        crate::parser::parse_module_source(&src, 0, &|_| false).map_err(|e| CompileError {
            message: format!(
                "internal: the derived `{}` method does not parse: {e:?}",
                method.name()
            ),
            span: Span::default(),
        })?;
    let Some(decl) = module.stmts.pop().map(|s| s.kind) else {
        return Err(CompileError {
            message: format!(
                "internal: no `fn` in the derived `{}` method",
                method.name()
            ),
            span: Span::default(),
        });
    };
    let StmtKind::Fn(mut f) = decl else {
        return Err(CompileError {
            message: format!(
                "internal: no `fn` in the derived `{}` method",
                method.name()
            ),
            span: Span::default(),
        });
    };
    crate::ast::mark_synth(&mut f.body);
    Ok(f)
}

fn struct_hash(fields: &[String]) -> String {
    let mut out = String::from("fn hash(self) -> int {\n    h := 0\n");
    for f in fields {
        out.push_str(&format!("    h = h ^ self.{f}.hash()\n"));
    }
    out.push_str("    return h\n}\n");
    out
}

fn struct_compare(fields: &[String]) -> String {
    let mut out = String::from("fn compare(self, other: Self) -> int {\n");
    for f in fields {
        out.push_str(&format!("    c := self.{f}.compare(other.{f})\n"));
        out.push_str("    if c != 0 { return c }\n");
    }
    out.push_str("    return 0\n}\n");
    out
}
