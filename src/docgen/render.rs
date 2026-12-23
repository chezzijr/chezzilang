//! Markdown rendering of one embedded standard-library module AST.

use crate::ast::{Module, Stmt, StmtKind};
use crate::checker::is_module_private;

use super::signature as sig;

/// One rendered module page.
pub fn module_page(qualified: &str, module: &Module) -> String {
    let mut out = format!("# `{qualified}`\n\n");
    match module.doc.as_deref().map(str::trim) {
        Some(doc) if !doc.is_empty() => {
            out.push_str(doc);
            out.push_str("\n\n");
        }
        _ => {}
    }
    let mut sections = Sections::default();
    for stmt in &module.stmts {
        collect_stmt(stmt, &mut sections);
    }
    sections.emit(&mut out);
    out
}

/// First line of the module header doc, for the generated index.
pub fn first_doc_line(module: &Module) -> String {
    module
        .doc
        .as_deref()
        .and_then(|doc| doc.lines().map(str::trim).find(|l| !l.is_empty()))
        .map(|line| {
            let line = line.trim_start_matches("# ");
            match line.split_once(" — ") {
                Some((head, rest)) if head.starts_with("std.") => rest.to_string(),
                _ => line.to_string(),
            }
        })
        .unwrap_or_else(|| "(no module doc)".to_string())
}

/// A short summary of the public surface, for the generated index.
pub fn summary(module: &Module) -> String {
    let mut s = Sections::default();
    for stmt in &module.stmts {
        collect_stmt(stmt, &mut s);
    }
    let mut parts = Vec::new();
    if !s.constants.is_empty() {
        parts.push(count(s.constants.len(), "constant", "constants"));
    }
    if !s.protocols.is_empty() {
        parts.push(count(s.protocols.len(), "protocol", "protocols"));
    }
    if !s.types.is_empty() {
        parts.push(count(s.types.len(), "type", "types"));
    }
    if !s.functions.is_empty() {
        parts.push(count(s.functions.len(), "function", "functions"));
    }
    if parts.is_empty() {
        "no public declarations".to_string()
    } else {
        parts.join(", ")
    }
}

fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

#[derive(Default)]
struct Sections {
    constants: Vec<(String, String)>,
    protocols: Vec<ProtocolDoc>,
    types: Vec<TypeDoc>,
    functions: Vec<(String, String)>,
}

struct ProtocolDoc {
    header: String,
    doc: String,
    members: Vec<(String, String)>,
}

struct TypeDoc {
    header: String,
    doc: String,
    /// Variants for an enum, fields for a struct; empty for aliases/native types.
    members_label: Option<&'static str>,
    members: Vec<(String, String)>,
    methods: Vec<(String, String)>,
}

impl Sections {
    fn emit(&self, out: &mut String) {
        if !self.constants.is_empty() {
            out.push_str("## Constants\n\n");
            for (signature, doc) in &self.constants {
                push_decl(out, "###", signature, doc);
            }
        }
        if !self.protocols.is_empty() {
            out.push_str("## Protocols\n\n");
            for protocol in &self.protocols {
                out.push_str(&format!("### `{}`\n\n", protocol.header));
                push_doc(out, &protocol.doc);
                for (signature, doc) in &protocol.members {
                    push_decl(out, "####", signature, doc);
                }
            }
        }
        if !self.types.is_empty() {
            out.push_str("## Types\n\n");
            for ty in &self.types {
                out.push_str(&format!("### `{}`\n\n", ty.header));
                push_doc(out, &ty.doc);
                if let Some(label) = ty.members_label
                    && !ty.members.is_empty()
                {
                    out.push_str(&format!("**{label}**\n\n"));
                    for (signature, doc) in &ty.members {
                        push_bullet(out, signature, doc);
                    }
                    out.push('\n');
                }
                for (signature, doc) in &ty.methods {
                    push_decl(out, "####", signature, doc);
                }
            }
        }
        if !self.functions.is_empty() {
            out.push_str("## Functions\n\n");
            for (signature, doc) in &self.functions {
                push_decl(out, "###", signature, doc);
            }
        }
    }
}

fn push_decl(out: &mut String, level: &str, signature: &str, doc: &str) {
    out.push_str(&format!("{level} `{signature}`\n\n"));
    push_doc(out, doc);
}

fn push_doc(out: &mut String, doc: &str) {
    let doc = doc.trim();
    if !doc.is_empty() {
        out.push_str(doc);
        out.push_str("\n\n");
    }
}

fn push_bullet(out: &mut String, signature: &str, doc: &str) {
    let doc = doc.trim();
    out.push_str(&format!("- `{signature}`"));
    if doc.is_empty() {
        out.push('\n');
    } else {
        out.push_str(" — ");
        out.push_str(&doc.replace('\n', "\n  "));
        out.push('\n');
    }
}

fn doc_of(doc: &Option<String>) -> String {
    doc.clone().unwrap_or_default()
}

fn collect_stmt(stmt: &Stmt, sections: &mut Sections) {
    match &stmt.kind {
        StmtKind::Fn(decl) => {
            if !is_module_private(&decl.name) {
                sections
                    .functions
                    .push((sig::fn_sig(decl), doc_of(&decl.doc)));
            }
        }
        StmtKind::Native(decl) => {
            if !is_module_private(&decl.name) {
                sections
                    .functions
                    .push((sig::native_sig(decl), doc_of(&decl.doc)));
            }
        }
        StmtKind::Struct {
            name,
            type_params,
            protocols,
            fields,
            methods,
            doc,
            ..
        } => {
            if is_module_private(name) {
                return;
            }
            let header = format!(
                "struct {name}{}{}",
                sig::type_params(type_params),
                sig::protocol_list(protocols)
            );
            let members = fields
                .iter()
                .filter(|f| !is_module_private(&f.name))
                .map(|f| {
                    (
                        sig::field_sig(&f.name, &f.ty, f.default.as_ref()),
                        doc_of(&f.doc),
                    )
                })
                .collect();
            let methods = decl_methods(methods);
            sections.types.push(TypeDoc {
                header,
                doc: doc_of(doc),
                members_label: Some("Fields"),
                members,
                methods,
            });
        }
        StmtKind::Enum {
            name,
            type_params,
            protocols,
            variants,
            methods,
            doc,
            ..
        } => {
            if is_module_private(name) {
                return;
            }
            let header = format!(
                "enum {name}{}{}",
                sig::type_params(type_params),
                sig::protocol_list(protocols)
            );
            let members = variants
                .iter()
                .filter(|v| !is_module_private(&v.name))
                .map(|v| (sig::variant_sig(&v.name, &v.payload), doc_of(&v.doc)))
                .collect();
            let methods = decl_methods(methods);
            sections.types.push(TypeDoc {
                header,
                doc: doc_of(doc),
                members_label: Some("Variants"),
                members,
                methods,
            });
        }
        StmtKind::NativeStruct {
            name,
            type_params,
            protocols,
            fields,
            methods,
            bodied_methods,
            doc,
            ..
        } => {
            if is_module_private(name) {
                return;
            }
            let header = format!(
                "native struct {name}{}{}",
                sig::type_params(type_params),
                sig::protocol_list(protocols)
            );
            let members = fields
                .iter()
                .filter(|f| !is_module_private(&f.name))
                .map(|f| {
                    (
                        sig::field_sig(&f.name, &f.ty, f.default.as_ref()),
                        doc_of(&f.doc),
                    )
                })
                .collect();
            let mut all_methods = decl_methods(bodied_methods);
            all_methods.extend(
                methods
                    .iter()
                    .filter(|m| !is_module_private(&m.name))
                    .map(|m| (sig::native_sig(m), doc_of(&m.doc))),
            );
            sections.types.push(TypeDoc {
                header,
                doc: doc_of(doc),
                members_label: Some("Fields"),
                members,
                methods: all_methods,
            });
        }
        StmtKind::NativeEnum {
            name,
            type_params,
            protocols,
            variants,
            methods,
            bodied_methods,
            doc,
            ..
        } => {
            if is_module_private(name) {
                return;
            }
            let mut all_methods = decl_methods(bodied_methods);
            // The prelude's two native enums are the hidden carriers behind `T?` / `T!E`: their bare
            // names and variants are not user syntax, so the page shows the type a user writes.
            if crate::ast::is_carrier_enum(name) {
                let args = type_params
                    .iter()
                    .map(|p| crate::ast::Type::named(p.name.clone()))
                    .collect();
                sections.types.push(TypeDoc {
                    header: crate::ast::type_source(&crate::ast::Type::Generic(
                        name.clone(),
                        args,
                        Default::default(),
                    )),
                    doc: doc_of(doc),
                    members_label: None,
                    members: Vec::new(),
                    methods: all_methods,
                });
                return;
            }
            let header = format!(
                "native enum {name}{}{}",
                sig::type_params(type_params),
                sig::protocol_list(protocols)
            );
            let members = variants
                .iter()
                .filter(|v| !is_module_private(&v.name))
                .map(|v| (sig::variant_sig(&v.name, &v.payload), doc_of(&v.doc)))
                .collect();
            all_methods.extend(
                methods
                    .iter()
                    .filter(|m| !is_module_private(&m.name))
                    .map(|m| (sig::native_sig(m), doc_of(&m.doc))),
            );
            sections.types.push(TypeDoc {
                header,
                doc: doc_of(doc),
                members_label: Some("Variants"),
                members,
                methods: all_methods,
            });
        }
        StmtKind::Protocol {
            name,
            type_params,
            methods,
            embeds,
            doc,
            ..
        } => {
            if is_module_private(name) {
                return;
            }
            let header = format!(
                "protocol {name}{}{}",
                sig::type_params(type_params),
                sig::bounds_list(embeds)
            );
            let members = methods
                .iter()
                .filter(|m| !is_module_private(&m.name))
                .map(|m| (sig::method_sig(m), doc_of(&m.doc)))
                .collect();
            sections.protocols.push(ProtocolDoc {
                header,
                doc: doc_of(doc),
                members,
            });
        }
        StmtKind::TypeAlias { name, ty, doc, .. } => {
            if is_module_private(name) {
                return;
            }
            sections.types.push(TypeDoc {
                header: format!("type {name} = {}", crate::ast::type_source(ty)),
                doc: doc_of(doc),
                members_label: None,
                members: Vec::new(),
                methods: Vec::new(),
            });
        }
        StmtKind::NativeType {
            name,
            underlying,
            doc,
            ..
        } => {
            if is_module_private(name) {
                return;
            }
            let header = match underlying {
                Some(ty) => format!("native type {name} = {}", crate::ast::type_source(ty)),
                None => format!("native type {name}"),
            };
            sections.types.push(TypeDoc {
                header,
                doc: doc_of(doc),
                members_label: None,
                members: Vec::new(),
                methods: Vec::new(),
            });
        }
        StmtKind::Let {
            target,
            ty,
            value,
            is_const,
            doc,
        } => {
            let crate::ast::Pattern::Ident(name, _, _) = target else {
                return;
            };
            if is_module_private(name) {
                return;
            }
            let signature = match ty {
                Some(ty) => format!(
                    "{name}: {}{}",
                    if *is_const { "const " } else { "" },
                    crate::ast::type_source(ty)
                ),
                None => format!("{name} = {}", sig::expr_source(value)),
            };
            sections.constants.push((signature, doc_of(doc)));
        }
        StmtKind::Import(_)
        | StmtKind::Assign { .. }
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
        | StmtKind::Assert { .. }
        | StmtKind::Expr(_) => {}
    }
}

fn decl_methods(methods: &[crate::ast::FnDecl]) -> Vec<(String, String)> {
    methods
        .iter()
        .filter(|m| !is_module_private(&m.name))
        .map(|m| (sig::fn_sig(m), doc_of(&m.doc)))
        .collect()
}
