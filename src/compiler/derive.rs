//! Compiler: the body of a field-wise derived `hash`/`compare`.
//!
//! The checker decides a derive (`DerivedTable`): a struct or enum that lists the std `Hashable`/`Comparable`
//! and writes no method of its name gets one over its fields or payloads. This module turns that decision into
//! the one method text the parser and the ordinary method compiler already handle — no second AST
//! builder. `hash` combines member hashes with `^` (addition would fault on i64 overflow); equal
//! values therefore hash equal, and collisions are allowed. `compare` is lexicographic. An enum orders
//! by the variant's place in the declaration, then by payload (Rust's derived `Ord`).
//!
//! The body is marked [`crate::ast::NodeId::SYNTH`]: the checker never walked it, and the compiler
//! answers a SYNTH ident, field or pattern head from its shape.

use crate::ast::{Field, FnDecl, Span, StmtKind, Variant};
use crate::base::op::CompileError;
use crate::checker::DerivedMethod;

/// What a derived method reads: the fields of a struct, or the name and variants of an enum.
pub(super) enum Shape<'a> {
    Struct(&'a [Field]),
    Enum(&'a str, &'a [Variant]),
}

/// Parse the derived method over `shape` into its declaration.
pub(super) fn synthesize(method: DerivedMethod, shape: Shape) -> Result<FnDecl, CompileError> {
    let src = match (method, shape) {
        (DerivedMethod::Hash, Shape::Struct(fields)) => struct_hash(fields),
        (DerivedMethod::Compare, Shape::Struct(fields)) => struct_compare(fields),
        (DerivedMethod::Hash, Shape::Enum(name, variants)) => enum_hash(name, variants),
        (DerivedMethod::Compare, Shape::Enum(name, variants)) => enum_compare(name, variants),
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

fn struct_hash(fields: &[Field]) -> String {
    let mut out = String::from("fn hash(self) -> int {\n    h := 0\n");
    for f in fields {
        let f = &f.name;
        out.push_str(&format!("    h = h ^ self.{f}.hash()\n"));
    }
    out.push_str("    return h\n}\n");
    out
}

fn struct_compare(fields: &[Field]) -> String {
    let mut out = String::from("fn compare(self, other: Self) -> int {\n");
    for f in fields {
        let f = &f.name;
        out.push_str(&format!("    c := self.{f}.compare(other.{f})\n"));
        out.push_str("    if c != 0 { return c }\n");
    }
    out.push_str("    return 0\n}\n");
    out
}

/// `Name.V(p0, p1)`: the pattern of variant `v`, its payloads bound to `<binder><index>`.
fn variant_pattern(name: &str, v: &Variant, binder: &str) -> String {
    let binds: Vec<String> = payload_names(v, binder);
    if binds.is_empty() {
        format!("{name}.{}", v.name)
    } else {
        format!("{name}.{}({})", v.name, binds.join(", "))
    }
}

fn payload_names(v: &Variant, binder: &str) -> Vec<String> {
    (0..v.payload.len())
        .map(|i| format!("{binder}{i}"))
        .collect()
}

fn enum_hash(name: &str, variants: &[Variant]) -> String {
    let mut out = String::from("fn hash(self) -> int {\n    match self {\n");
    for (at, v) in variants.iter().enumerate() {
        let parts: Vec<String> = std::iter::once(at.to_string())
            .chain(payload_names(v, "p"))
            .collect();
        out.push_str(&format!(
            "        {} {{ return ({},).hash() }}\n",
            variant_pattern(name, v, "p"),
            parts.join(", ")
        ));
    }
    out.push_str("    }\n}\n");
    out
}

fn enum_compare(name: &str, variants: &[Variant]) -> String {
    let mut out = String::from("fn compare(self, other: Self) -> int {\n");
    for (at_name, of) in [("a", "self"), ("b", "other")] {
        out.push_str(&format!("    {at_name} := match {of} {{\n"));
        for (at, v) in variants.iter().enumerate() {
            out.push_str(&format!(
                "        {}: {at}\n",
                variant_pattern(name, v, "_p")
            ));
        }
        out.push_str("    }\n");
    }
    out.push_str("    if a != b { return a.compare(b) }\n");
    let with_payload: Vec<&Variant> = variants.iter().filter(|v| !v.payload.is_empty()).collect();
    if !with_payload.is_empty() {
        out.push_str("    match (self, other) {\n");
        for v in with_payload {
            out.push_str(&format!(
                "        ({}, {}) {{\n",
                variant_pattern(name, v, "p"),
                variant_pattern(name, v, "q")
            ));
            for i in 0..v.payload.len() {
                out.push_str(&format!("            c := p{i}.compare(q{i})\n"));
                out.push_str("            if c != 0 { return c }\n");
            }
            out.push_str("        }\n");
        }
        out.push_str("        _ {}\n    }\n");
    }
    out.push_str("    return 0\n}\n");
    out
}
