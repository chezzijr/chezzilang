//! Resolver: which package a module belongs to and how its import heads mount.
//!
//! A `Package` is one directory with a `chezzi.toml`. The entry package's root is the project root;
//! every dependency is another package in the set. `PackageSet::of` answers "which package owns this
//! file" by the longest root prefix, so a dependency nested inside another package wins.
//!
//! Imports are per package: `deps` is that package's own `[dependencies]` alias table, and
//! `libraries` is its own `[libraries]` table. Neither leaks to a consumer, which is what makes a
//! transitive dependency non-importable.

use std::path::{Path, PathBuf};

/// One package: a root directory, its direct dependency aliases, and the shared libraries it ships.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Package {
    /// Canonical package root (the directory holding `chezzi.toml`).
    pub root: PathBuf,
    /// `alias -> dependency root`, from THIS package's manifest only.
    pub deps: Vec<(String, PathBuf)>,
    /// `extern` library name -> absolute `.so` path, from THIS package's manifest only.
    pub libraries: Vec<(String, PathBuf)>,
}

impl Package {
    /// A package with no dependencies and no libraries (an ordinary single-root project).
    pub fn single(root: PathBuf) -> Self {
        Package {
            root,
            deps: Vec::new(),
            libraries: Vec::new(),
        }
    }

    /// The root of direct dependency `name`, when this package declares it.
    pub fn dep(&self, name: &str) -> Option<&Path> {
        self.deps
            .iter()
            .find(|(alias, _)| alias == name)
            .map(|(_, root)| root.as_path())
    }

    /// The absolute `.so` for library `name`, when this package declares it.
    pub fn library(&self, name: &str) -> Option<&Path> {
        self.libraries
            .iter()
            .find(|(alias, _)| alias == name)
            .map(|(_, path)| path.as_path())
    }
}

/// Every package in one program: the entry package plus the transitive closure of its dependencies.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PackageSet {
    pub packages: Vec<Package>,
}

impl PackageSet {
    /// The set for a program with no dependencies.
    pub fn single(root: PathBuf) -> Self {
        PackageSet {
            packages: vec![Package::single(root)],
        }
    }

    /// The package that owns `path`: the one whose root is the longest component-wise prefix.
    ///
    /// `packages` is never empty (every construction adds the entry package), so the fallback is
    /// the entry package for a path outside every root (the embedded stdlib).
    pub fn of(&self, path: &Path) -> &Package {
        self.packages
            .iter()
            .filter(|p| path.starts_with(&p.root))
            .max_by_key(|p| p.root.components().count())
            .unwrap_or_else(|| {
                self.packages
                    .first()
                    .expect("a PackageSet passed to `of` holds at least the entry package")
            })
    }
}
