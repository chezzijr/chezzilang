//! The `@macro` expansion seam: resolve the graph, run the expander on it, then desugar.
//!
//! Expansion produces new AST (a generated expression, later a generated member), so it MUST run
//! before desugar/checker/compiler. The expander itself lives above this crate because it executes
//! Chezzi code on the VM (plan D5); this module only names the seam.

use super::*;

/// Like [`build_graph`], with every input of the graph given and `expand` run on the resolved graph
/// BEFORE desugaring. The CLI, the test runner and the LSP call it through `macro_expand`. `expand`
/// errors are attributed to the module that holds the failing span, exactly as desugar's failures are.
pub fn build_graph_with_expander(
    entry: &Path,
    entry_source: Option<String>,
    root_override: Option<PathBuf>,
    packages: Option<PackageSet>,
    expand: &mut dyn FnMut(&mut ModuleGraph) -> Result<(), ResolveError>,
) -> Result<ModuleGraph, ResolveError> {
    let mut graph = resolve_graph(entry, entry_source, root_override, packages)?;
    if let Err(mut e) = expand(&mut graph) {
        if e.path.is_none() {
            e.path = graph
                .modules
                .iter()
                .find(|m| m.file == e.span.file)
                .map(|m| m.id.0.clone());
        }
        return Err(e);
    }
    finish_graph(graph)
}
