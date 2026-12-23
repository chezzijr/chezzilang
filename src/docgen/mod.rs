//! Generated standard-library documentation.
//!
//! The reference is rendered on demand from the embedded `std/**/*.chz` ASTs — the same source
//! and declarations the compiler reads — so it can never drift from the implementation. Only
//! public declarations (`checker::is_module_private` rule) are rendered.

mod render;
mod signature;

pub(crate) use signature::expr_source;

#[cfg(test)]
mod tests;

/// The generated stdlib pages, in bundle order: the builtins page first, then every module sorted
/// by qualified name.
fn catalog() -> Vec<(String, usize)> {
    let mut out: Vec<(String, usize)> = crate::native::std_embed::STD_FILES
        .iter()
        .enumerate()
        .map(|(index, (rel, _))| (qualified_name(rel), index))
        .collect();
    out.sort_by(|a, b| {
        let rank = |name: &str| usize::from(name != "std.prelude");
        rank(&a.0).cmp(&rank(&b.0)).then_with(|| a.0.cmp(&b.0))
    });
    out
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

/// The generated stdlib index: every module with its first doc line and a summary of its public
/// surface.
pub fn render_index() -> String {
    let catalog = catalog();
    let mut prelude = None;
    let mut modules = Vec::new();
    for (name, index) in catalog {
        let (module, _) = crate::native::std_embed::decode_ast(index)
            .unwrap_or_else(|| panic!("embedded std module {name} does not decode"));
        let summary = render::summary(&module);
        let line = render::first_doc_line(&module);
        let entry = format!("- `{name}` — {line} ({summary})\n");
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
    let (module, _) = crate::native::std_embed::decode_ast(index)?;
    Some(render::module_page(&name, &module))
}

/// Every generated stdlib page concatenated under one heading, for the `llms` bundle.
pub fn render_bundle() -> String {
    let mut out = String::from(
        "# Chezzi standard library (generated)\n\n\
         Every module below is rendered from the embedded `std/**/*.chz` declarations.\n\n",
    );
    for (name, index) in catalog() {
        let (module, _) = crate::native::std_embed::decode_ast(index)
            .unwrap_or_else(|| panic!("embedded std module {name} does not decode"));
        out.push_str(&format!("# ===== {name} =====\n\n"));
        out.push_str(&render::module_page(&name, &module));
        out.push('\n');
    }
    out
}
