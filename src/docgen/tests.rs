//! Unit tests for generated stdlib documentation.

use super::*;

fn page(name: &str) -> String {
    render_topic(name).unwrap_or_else(|| panic!("missing generated page {name}"))
}

#[test]
fn index_lists_every_embedded_module_once() {
    let index = render_index();
    for name in page_names().into_iter().skip(1) {
        assert_eq!(
            index.matches(&format!("- `{name}` — ")).count(),
            1,
            "index should list {name} once"
        );
    }
    assert!(index.starts_with("# Chezzi standard library\n"));
    assert!(index.contains("## Builtins and runtime types"));
    assert!(index.contains("std.prelude"));
    assert!(index.contains("- `std.signal` — "));
    assert!(!index.contains("std._"), "an internal module has no page");
    assert!(!index.contains("._names"), "an internal module has no page");
    for name in page_names().into_iter().skip(1) {
        let entry = index
            .lines()
            .find(|l| l.starts_with(&format!("- `{name}` — ")));
        let about = entry.unwrap().rsplit_once(" (").unwrap().0;
        assert!(about.ends_with('.'), "a cut summary: {about}");
        assert!(!about.contains(" — std."), "the name twice: {about}");
    }
    let signal = page("std.signal");
    assert!(signal.contains("enum Signal"), "{signal}");
    assert!(signal.contains("INT: const Signal"), "{signal}");
}

#[test]
fn module_page_renders_signatures_and_docs() {
    let math = page("std.math");
    assert!(math.starts_with("# `std.math`\n"));
    assert!(math.contains("## Functions"));
    assert!(math.contains("### `native fn sqrt(x: float) -> float`"));
    assert!(math.contains("### `native fn abs[T: Num](x: T) -> T`"));
    assert!(math.contains("square root"));
    assert!(math.contains("PI: const float"));

    let collection = page("std.concurrency.collection");
    assert!(collection.contains("### `struct ConcurrentMap[K: Hashable, V](Sized, Contains[K])`"));
    assert!(collection.contains("- `inner: concurrency.RwShared[Map[K, V]]`"));
    assert!(collection.contains("#### `fn get(self, key: K) -> V?`"));
}

#[test]
fn private_declarations_are_hidden() {
    let fs = page("std.fs");
    assert!(!fs.contains("native fn _list_dir"));
    assert!(!fs.contains("_list_dir"));
    let broadcast = page("std.concurrency.broadcast");
    assert!(
        !broadcast.contains("`_ch:"),
        "private fields must not render"
    );
    assert!(
        !broadcast.contains("`_next:"),
        "private fields must not render"
    );
}

#[test]
fn hidden_carrier_enums_render_only_through_the_module_header() {
    let prelude = page("std.prelude");
    assert!(!prelude.contains("native enum Option"));
    assert!(!prelude.contains("native enum Result"));
    assert!(prelude.contains("`T?` is a value"));
    assert!(prelude.contains("`T!E` is a value or an error"));
}

#[test]
fn rendering_is_deterministic() {
    assert_eq!(render_index(), render_index());
    assert_eq!(page("std.prelude"), page("std.prelude"));
    assert_eq!(render_bundle(), render_bundle());
}

#[test]
fn unknown_topic_is_none() {
    assert!(render_topic("std.no_such_module").is_none());
    assert!(render_topic("math").is_none());
}

/// Every public declaration and member across all embedded std modules, with its doc text.
fn public_docs(module: &crate::ast::Module) -> Vec<(String, Option<String>)> {
    use crate::ast::{Pattern, StmtKind};
    use crate::checker::is_module_private;
    let mut out = Vec::new();
    let mut push = |owner: Option<&str>, leaf: &str, doc: &Option<String>| {
        if owner.is_some_and(is_module_private) || is_module_private(leaf) {
            return;
        }
        let name = match owner {
            Some(owner) => format!("{owner}.{leaf}"),
            None => leaf.to_string(),
        };
        out.push((name, doc.clone()));
    };
    for stmt in &module.stmts {
        match &stmt.kind {
            StmtKind::Fn(d) => push(None, &d.name, &d.doc),
            StmtKind::Native(d) => push(None, &d.name, &d.doc),
            StmtKind::Struct {
                name,
                fields,
                methods,
                doc,
                ..
            } => {
                push(None, name, doc);
                for f in fields {
                    push(Some(name), &f.name, &f.doc);
                }
                for m in methods {
                    push(Some(name), &m.name, &m.doc);
                }
            }
            StmtKind::Enum {
                name,
                variants,
                methods,
                doc,
                ..
            } => {
                push(None, name, doc);
                for v in variants {
                    push(Some(name), &v.name, &v.doc);
                }
                for m in methods {
                    push(Some(name), &m.name, &m.doc);
                }
            }
            StmtKind::NativeStruct {
                name,
                fields,
                methods,
                bodied_methods,
                doc,
                ..
            } => {
                push(None, name, doc);
                for f in fields {
                    push(Some(name), &f.name, &f.doc);
                }
                for m in methods {
                    push(Some(name), &m.name, &m.doc);
                }
                for m in bodied_methods {
                    push(Some(name), &m.name, &m.doc);
                }
            }
            StmtKind::NativeEnum {
                name,
                variants,
                methods,
                doc,
                ..
            } => {
                push(None, name, doc);
                for v in variants {
                    push(Some(name), &v.name, &v.doc);
                }
                for m in methods {
                    push(Some(name), &m.name, &m.doc);
                }
            }
            StmtKind::Protocol {
                name, methods, doc, ..
            } => {
                push(None, name, doc);
                for m in methods {
                    push(Some(name), &m.name, &m.doc);
                }
            }
            StmtKind::TypeAlias { name, doc, .. } => push(None, name, doc),
            StmtKind::NativeType { name, doc, .. } => push(None, name, doc),
            StmtKind::Let { target, doc, .. } => {
                if let Pattern::Ident(name, _, _) = target {
                    push(None, name, doc);
                }
            }
            _ => {}
        }
    }
    out
}

#[test]
fn every_public_std_decl_carries_a_doc() {
    let mut missing = Vec::new();
    for (index, (rel, _)) in crate::native::std_embed::STD_FILES.iter().enumerate() {
        let (module, _) = crate::native::std_embed::decode_ast(index).unwrap();
        for (name, doc) in public_docs(&module) {
            let text = doc.as_deref().unwrap_or("").trim();
            if text.is_empty() {
                missing.push(format!("std/{rel}: {name}"));
            } else if text.starts_with("---") {
                missing.push(format!("std/{rel}: {name} (section header, not a doc)"));
            }
        }
    }
    assert!(
        missing.is_empty(),
        "{} public std declarations lack a doc:\n  {}",
        missing.len(),
        missing.join("\n  ")
    );
}
