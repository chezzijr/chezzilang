//! The module that a file is. Its own file, because the build script of chezzi-base reads it too
//! (`src/base/build_methods.rs`).

/// The dotted path of the module in file `rel`, relative to the root that imports start from:
/// `a/b.chz` is `a.b`, and the front file `a/mod.chz` is the directory `a`. A `mod.chz` at the root
/// itself is `""`.
pub fn module_of(rel: &str) -> String {
    let stem = rel.strip_suffix(".chz").unwrap_or(rel);
    let path = match stem.strip_suffix("mod") {
        Some(dir) if dir.is_empty() || dir.ends_with('/') => dir.trim_end_matches('/'),
        _ => stem,
    };
    path.replace('/', ".")
}
