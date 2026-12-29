//! Generated standard-library documentation.
//!
//! The reference is rendered on demand from the embedded `std/**/*.chz` ASTs — the same source
//! and declarations the compiler reads — so it can never drift from the implementation. Only
//! public declarations (`checker::is_module_private` rule) are rendered.

mod render;
mod signature;

#[cfg(test)]
mod tests;

/// The generated stdlib pages, in bundle order: the builtins page first, then every module sorted
/// by qualified name. A `_` module (`std._signal`) is internal to std and has no page.
fn catalog() -> Vec<(String, usize)> {
    let mut out: Vec<(String, usize)> = crate::native::std_embed::STD_FILES
        .iter()
        .enumerate()
        .map(|(index, (rel, _))| (qualified_name(rel), index))
        .filter(|(name, _)| !crate::native::std_embed::is_internal(name))
        .collect();
    out.sort_by(|a, b| {
        let rank = |name: &str| usize::from(name != "std.prelude");
        rank(&a.0).cmp(&rank(&b.0)).then_with(|| a.0.cmp(&b.0))
    });
    out
}

/// The module `index` as its page shows it: with the declarations of its internal part
/// (`std.signal._names`), which it offers as its own.
fn page_module(index: usize) -> Option<crate::ast::Module> {
    use crate::native::std_embed::{STD_FILES, decode_ast, is_internal, public_home};
    let (mut module, _) = decode_ast(index)?;
    let name = qualified_name(STD_FILES[index].0);
    for (part, (rel, _)) in STD_FILES.iter().enumerate() {
        let path = qualified_name(rel);
        if is_internal(&path) && path != name && public_home(&path) == name {
            module.stmts.extend(decode_ast(part)?.0.stmts);
        }
    }
    Some(module)
}

/// `math.chz` → `std.math`, `concurrency/collection.chz` → `std.concurrency.collection`.
fn qualified_name(rel: &str) -> String {
    let stem = rel.strip_suffix(".chz").unwrap_or(rel);
    format!("std.{}", stem.replace('/', "."))
}

/// Every generated page name (`std` plus `std.<module>`), in index order.
pub fn page_names() -> Vec<String> {
    let mut out = vec!["std".to_string()];
    out.extend(catalog().into_iter().map(|(name, _)| name));
    out
}

/// The generated stdlib index: every module with its first doc paragraph and a summary of its public
/// surface.
pub fn render_index() -> String {
    let catalog = catalog();
    let mut prelude = None;
    let mut modules = Vec::new();
    for (name, index) in catalog {
        let module = page_module(index)
            .unwrap_or_else(|| panic!("embedded std module {name} does not decode"));
        let summary = render::summary(&module);
        let about = render::first_doc_paragraph(&module);
        let entry = format!("- `{name}` — {about} ({summary})\n");
        if name == "std.prelude" {
            prelude = Some(entry);
        } else {
            modules.push(entry);
        }
    }
    let mut out = String::from(
        "# Chezzi standard library\n\n\
         Generated from the embedded `std/**/*.chz` declarations — the same source the compiler \
         reads.\n\n",
    );
    if let Some(prelude) = prelude {
        out.push_str("## Builtins and runtime types\n\n");
        out.push_str(&prelude);
        out.push('\n');
    }
    out.push_str("## Modules\n\n");
    for entry in modules {
        out.push_str(&entry);
    }
    out.push_str(
        "\nPrint a module page with `chezzi docs std.<module>` (for example `chezzi docs \
         std.math`).\n",
    );
    out
}

/// The page for `topic` when it is `std` (the index) or `std.<module>` (one module page), or
/// `None` for any other spelling.
pub fn render_topic(topic: &str) -> Option<String> {
    if topic == "std" {
        return Some(render_index());
    }
    let (name, index) = catalog().into_iter().find(|(name, _)| name == topic)?;
    let module = page_module(index)?;
    Some(render::module_page(&name, &module))
}

/// Every generated stdlib page concatenated under one heading, for the `llms` bundle.
pub fn render_bundle() -> String {
    let mut out = String::from(
        "# Chezzi standard library (generated)\n\n\
         Every module below is rendered from the embedded `std/**/*.chz` declarations.\n\n",
    );
    for (name, index) in catalog() {
        let module = page_module(index)
            .unwrap_or_else(|| panic!("embedded std module {name} does not decode"));
        out.push_str(&format!("# ===== {name} =====\n\n"));
        out.push_str(&render::module_page(&name, &module));
        out.push('\n');
    }
    out
}
