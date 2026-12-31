//! Resolver unit tests: imports, roots, cycles, std source, depth, prelude.
use super::*;

use crate::test_support::TmpDir;

// 0-std. `std.*` module source comes from the EMBEDDED table (an installed binary has no checkout).
// NOTE: this must never set/unset `$CHEZZI_STD` — it is process-global and every other test in this
// parallel harness builds graphs through `std_root()`. The env arm is verified E2E in the shell.
#[test]
fn std_source_serves_std_from_embedded() {
    let d = |segs: &[&str]| -> Vec<String> { segs.iter().map(|s| s.to_string()).collect() };

    for segs in [
        &["std", "prelude"][..],
        &["std", "math"][..],                      // file-backed native module
        &["std", "concurrency", "collection"][..], // nested dir
    ] {
        let src = std_source(&d(segs))
            .unwrap_or_else(|e| panic!("std_source({segs:?}) missed ({e:?}) — not embedded?"));
        assert!(!src.is_empty(), "{segs:?} embedded source is empty");
    }

    // Same bytes as the embedded table (no disk in the no-env path).
    assert_eq!(
        std_source(&d(&["std", "math"])).unwrap(),
        std_embed::lookup("math.chz").unwrap()
    );

    // A std module that does not exist → NoSuchModule (a clean diagnostic, not a disk read).
    assert!(matches!(
        std_source(&d(&["std", "nope"])),
        Err(StdMiss::NoSuchModule)
    ));
    // Non-std paths are never intercepted — they stay project-root disk reads.
    assert!(matches!(
        std_source(&d(&["myapp", "util"])),
        Err(StdMiss::NotStd)
    ));
}

/// `paths::locate_std` (a dotted path to its file) and `std_embed::module_of` (a file to its dotted
/// path) are the two directions of one rule.
#[test]
fn every_std_file_is_the_file_of_its_module() {
    for (rel, _) in std_embed::STD_FILES {
        let module = std_embed::module_of(rel);
        let segs: Vec<String> = module.split('.').map(str::to_string).collect();
        assert_eq!(paths::locate_std(&segs).as_deref(), Ok(*rel), "{module}");
    }
}

// 0-std-override. A FAILED read out of a `$CHEZZI_STD` tree must name that tree + the real IO
// error — never claim "no such module in the stdlib", which is false (the module IS embedded) and
// hides the one thing the user can act on: the path they supplied. `std_source` reads the env var,
// so exercise `std_miss_message` on the constructed miss rather than mutating process-global env
// (this harness runs in parallel; see the note on `std_source_serves_std_from_embedded`).
#[test]
fn override_read_failure_names_the_override_path_not_the_stdlib() {
    let dotted = vec!["std".to_string(), "math".to_string()];
    let miss = StdMiss::OverrideRead {
        path: PathBuf::from("/typo/std/math.chz"),
        err: std::io::Error::new(std::io::ErrorKind::PermissionDenied, "permission denied"),
    };
    let msg = std_miss_message(&dotted, &miss);
    assert!(msg.contains("/typo/std/math.chz"), "msg: {msg}");
    assert!(msg.contains("CHEZZI_STD"), "msg: {msg}");
    assert!(msg.contains("permission denied"), "msg: {msg}");
    assert!(
        !msg.contains("no such module"),
        "a failed override read must not assert the module is absent: {msg}"
    );
}

// 0-std-err. A missing `std.*` module must NOT leak the BUILD MACHINE's checkout path — on an
// installed binary that path is meaningless (and may not exist).
#[test]
fn missing_std_module_error_does_not_leak_build_path() {
    let d = TmpDir::new();
    let entry = d.write("main.chz", "import std.nope\n");
    let err = build_graph(&entry).expect_err("import std.nope must fail");
    assert!(err.message.contains("std.nope"), "msg: {}", err.message);
    assert!(err.message.contains("stdlib"), "msg: {}", err.message);
    assert!(
        !err.message
            .contains(&*crate::native::std_embed::checkout_root().to_string_lossy()),
        "the diagnostic leaks the build-time checkout path: {}",
        err.message
    );
}

// 0a. The entry-source override is used verbatim instead of reading the entry from disk.
#[test]
fn entry_source_override_used() {
    // A path that does not exist on disk: only the override lets this resolve.
    let graph = build_graph_with_entry_source(
        Path::new("/nonexistent/chezzi_editor/x.chz"),
        Some("x = 1\n".into()),
    )
    .expect("override source should resolve without a disk read");
    // The entry module's AST came from the override (one assignment statement).
    let entry = graph.modules.last().unwrap();
    assert_eq!(entry.id, graph.entry);
    assert_eq!(entry.ast.stmts.len(), 1);
}

// 0a2. The in-memory entry wins over disk even when a root is also pinned — the shape bare
// `chezzi run` needs: read once, then thread the source AND the root together.
#[test]
fn entry_source_and_root_prefers_the_in_memory_entry() {
    let d = TmpDir::new();
    d.write("chezzi.toml", "[project]\nentrypoint = \"main\"\n");
    let entry = d.write("main.chz", "(((\n");
    let root = d.join("");
    let graph = build_graph_with_entry_source_and_root(&entry, Some("x := 1\n".into()), Some(root))
        .expect("in-memory entry should resolve despite unparseable bytes on disk");
    let entry_mod = graph.modules.last().unwrap();
    assert_eq!(entry_mod.id, graph.entry);
    assert_eq!(entry_mod.ast.stmts.len(), 1);
}

// 0b. With `None`, behavior is identical to build_graph (reads the entry from disk).
#[test]
fn override_none_equals_disk() {
    let t = TmpDir::new();
    let entry = t.write("main.chz", "y = 2\nz = y + 1\n");
    let a = build_graph(&entry).expect("disk build");
    let b = build_graph_with_entry_source(&entry, None).expect("delegated build");
    assert_eq!(a.entry, b.entry);
    assert_eq!(a.modules.len(), b.modules.len());
    assert_eq!(
        a.modules.last().unwrap().ast.stmts.len(),
        b.modules.last().unwrap().ast.stmts.len()
    );
}

// 0c. std.prelude (phase 3a) is ALWAYS-LINKED into every graph, and the entry still lands LAST
// (the always-linked module is import-free, so it precedes the entry DFS).
#[test]
fn prelude_always_linked_and_entry_last() {
    let t = TmpDir::new();
    let entry = t.write("main.chz", "x = 1\n");
    let graph = build_graph(&entry).expect("build");
    assert!(
        graph.modules.iter().any(|m| m.dotted == ["std", "prelude"]),
        "std.prelude must be always-linked into the graph"
    );
    // The entry is still the final module.
    assert_eq!(graph.modules.last().unwrap().id, graph.entry);
    // Dedup: a second build doesn't double-count the prelude.
    let prelude_count = graph
        .modules
        .iter()
        .filter(|m| m.dotted == ["std", "prelude"])
        .count();
    assert_eq!(prelude_count, 1, "std.prelude must appear exactly once");
}

// 0d. When the ENTRY file IS the always-injected prelude stub, the always-injected `b.visit(...)`
// runs first and the entry's own visit is deduped by `visited` → without the resolver entry-last
// backstop the graph could end with `modules.last() != graph.entry`. The backstop moves the entry
// module to the tail so the positional-entry contract holds even here.
#[test]
fn entry_is_prelude_stub_still_designated_last() {
    // entry == std/prelude.chz: prelude is visited FIRST (and deduped when the entry re-visits it).
    let entry = std_root().join("prelude.chz");
    let graph = build_graph(&entry).expect("build (prelude entry)");
    assert_eq!(
        graph.modules.last().unwrap().id,
        graph.entry,
        "entry (std.prelude) must be the final module even when injected first"
    );
    assert_eq!(
        graph
            .modules
            .iter()
            .filter(|m| m.dotted == ["std", "prelude"])
            .count(),
        1,
        "std.prelude must appear exactly once"
    );
}

// 1. find_root walks up to the chezzi.toml marker.
#[test]
fn find_root_uses_chezzi_toml() {
    let t = TmpDir::new();
    t.write("chezzi.toml", "");
    let entry = t.write("sub/deep/main.chz", "fn main(): print(1)\n");
    let root = find_root(&entry);
    assert_eq!(canonical_or_abs(&root), canonical_or_abs(&t.0));
}

// 2. No marker anywhere → root is the entry's own dir (no run-relative footgun).
#[test]
fn find_root_falls_back_to_entry_dir() {
    let t = TmpDir::new();
    let entry = t.write("sub/main.chz", "fn main(): print(1)\n");
    let root = find_root(&entry);
    assert_eq!(canonical_or_abs(&root), canonical_or_abs(&t.join("sub")));
}

// 3. Local dotted path → <root>/a/b/c.chz.
#[test]
fn resolve_local_dotted_path() {
    let root = PathBuf::from("/proj");
    let std = PathBuf::from("/proj/std");
    let got = module_file(&["a".into(), "b".into(), "c".into()], &root, &std).unwrap();
    assert_eq!(got, PathBuf::from("/proj/a/b/c.chz"));
}

// 4. std.* resolves under the std dir (path only — std/ ships no content in M4.5).
#[test]
fn resolve_std_path_points_at_std_dir() {
    let root = PathBuf::from("/proj");
    let std = PathBuf::from("/somewhere/std");
    let got = module_file(&["std".into(), "io".into()], &root, &std).unwrap();
    assert_eq!(got, PathBuf::from("/somewhere/std/io.chz"));
}

// 5. A direct cycle is a clean error, not a stack overflow.
#[test]
fn cycle_detected_cleanly() {
    let t = TmpDir::new();
    let entry = t.write("a.chz", "import b\nfn main(): print(1)\n");
    t.write("b.chz", "import a\nfn f(): print(2)\n");
    let err = build_graph(&entry).unwrap_err();
    assert!(err.message.contains("cycle"), "got: {}", err.message);
    assert!(
        err.message.contains("a") && err.message.contains("b"),
        "got: {}",
        err.message
    );
}

// 6. A missing imported module is a clean error, not a panic.
#[test]
fn missing_module_is_clean_error() {
    let t = TmpDir::new();
    let entry = t.write("main.chz", "import nope.thing\nfn main(): print(1)\n");
    let err = build_graph(&entry).unwrap_err();
    assert!(
        err.message.contains("cannot find module"),
        "got: {}",
        err.message
    );
    assert!(err.message.contains("nope.thing"), "got: {}", err.message);
    // Entry-level import: no "in module" prefix (matches how type errors at entry level carry
    // no module attribution). Guards against over-prefixing once Bug-1 wraps with prefix().
    assert!(
        !err.message.contains("in module"),
        "entry-level import must not be module-prefixed, got: {}",
        err.message
    );
}

// 6b. A missing module imported from a NON-entry module names the importing module, so a
// user invoking the entry can tell which file `line N` is in. (Bug 1.)
#[test]
fn missing_module_in_imported_module_names_importer() {
    let t = TmpDir::new();
    let main = t.write("main.chz", "import deep\nfn main(): print(1)\n");
    t.write(
        "deep.chz",
        "# pad\n# pad\n# pad\nimport ghost from doesnotexist\nfn f(): print(1)\n",
    );
    let err = build_graph(&main).unwrap_err();
    assert!(
        err.message.contains("in module 'deep'"),
        "got: {}",
        err.message
    );
    assert!(
        err.message.contains("cannot find module 'doesnotexist'"),
        "got: {}",
        err.message
    );
    assert_eq!(err.span.line, 4, "span should point at the bad import line");
}

// 6c. A bare `import std` inside a NON-entry module likewise names the importing module. (Bug 1.)
#[test]
fn bare_std_in_imported_module_names_importer() {
    let t = TmpDir::new();
    let main = t.write("main.chz", "import deep\nfn main(): print(1)\n");
    t.write("deep.chz", "import std\nfn f(): print(1)\n");
    let err = build_graph(&main).unwrap_err();
    assert!(
        err.message.contains("reserved namespace"),
        "got: {}",
        err.message
    );
    assert!(
        err.message.contains("in module 'deep'"),
        "got: {}",
        err.message
    );
}

// 7. A bare `import std` is a clear reserved-namespace diagnostic, NOT a confusing internal
// install-path leak. A project-local `std.chz` next to main is intentionally ignored.
#[test]
fn bare_std_import_is_reserved_namespace() {
    let t = TmpDir::new();
    t.write("chezzi.toml", "");
    t.write("std.chz", "x = 1\n");
    let entry = t.write("main.chz", "import std\nfn main(): print(1)\n");
    let err = build_graph(&entry).unwrap_err();
    assert!(
        err.message.contains("reserved namespace"),
        "got: {}",
        err.message
    );
    // Must not leak the internal install path (`<crate>/std.chz`).
    assert!(!err.message.contains(".chz"), "got: {}", err.message);
}

// TICKET-175: `import std` stays a reserved namespace, so `std.math.X` after it is not a full
// path, and the error names the fix (`import std.math`).
#[test]
fn bare_std_import_keeps_full_paths_unavailable() {
    let t = TmpDir::new();
    let entry = t.write("main.chz", "import std\nprint(std.math.sqrt(9.0))\n");
    let err = build_graph(&entry).unwrap_err();
    assert!(
        err.message.contains("reserved namespace") && err.message.contains("e.g. 'std.math'"),
        "got: {}",
        err.message
    );
}

// 8. std.concurrency (phase 4c-concurrency) is FILE-BACKED: it keeps the `native` marker (runtime
// dispatch stays name-keyed / opcode-backed) but the resolver loads the REAL `std/concurrency/mod.chz`
// AST — its three `native struct` decls (Shared/RwShared/Atomic, WITH harvested method
// tables) are present, unlike a virtual native module's empty AST. This was the LAST virtual native
// std module; after its migration EVERY native std module is file-backed.
#[test]
fn native_std_module_is_file_backed() {
    let t = TmpDir::new();
    let entry = t.write("main.chz", "import std.concurrency\nfn main(): print(1)\n");
    let graph = build_graph(&entry).unwrap();
    let m = graph
        .modules
        .iter()
        .find(|m| m.label() == "std.concurrency")
        .expect("std.concurrency should be in the graph");
    // The native marker is KEPT (runtime member dispatch stays name-keyed / opcode-backed), but the
    // AST is the REAL file (non-empty), unlike the old virtual std.concurrency.
    assert_eq!(m.native, Some("std.concurrency"));
    assert!(
        !m.ast.stmts.is_empty(),
        "std.concurrency must load the real std/concurrency/mod.chz AST (native structs)"
    );
    assert!(
        m.ast.stmts.iter().any(|s| matches!(
            &s.kind,
            crate::ast::StmtKind::NativeStruct { name, .. } if name == "Shared"
        )),
        "std.concurrency AST must carry `native struct Shared`"
    );
    // Dependencies precede dependents: the native module loads before the entry.
    assert_eq!(graph.modules.last().unwrap().id, graph.entry);
}

// 8a. Every native module (`native::MODULES`) keeps the `native` marker (its member values come
// from the native registry) and loads its REAL `std/<M>.chz` AST, whose bodyless `native fn`
// decls the checker harvests as the sig source.
#[test]
fn every_native_module_loads_its_file() {
    for (name, _) in crate::native::MODULES {
        let t = TmpDir::new();
        let entry = t.write("main.chz", &format!("import {name}\nfn main(): print(1)\n"));
        let graph = build_graph(&entry).unwrap();
        let m = graph
            .modules
            .iter()
            .find(|m| m.label() == *name)
            .unwrap_or_else(|| panic!("{name} should be in the graph"));
        assert_eq!(m.native, Some(*name));
        assert!(
            m.ast.stmts.iter().any(|s| matches!(
                &s.kind,
                crate::ast::StmtKind::Native(_) | crate::ast::StmtKind::NativeStruct { .. }
            )),
            "{name} must load its real std file (a `native fn` or `native struct` decl)"
        );
    }
}

#[test]
fn math_loads_its_file_with_native_marker() {
    let t = TmpDir::new();
    let entry = t.write("main.chz", "import std.math\nfn main(): print(1)\n");
    let graph = build_graph(&entry).unwrap();
    let m = graph
        .modules
        .iter()
        .find(|m| m.label() == "std.math")
        .expect("std.math should be in the graph");
    assert_eq!(m.native, Some("std.math"));
    assert!(
        m.ast
            .stmts
            .iter()
            .any(|s| matches!(&s.kind, crate::ast::StmtKind::Native(d) if d.name == "sqrt")),
        "std.math must load the real std/math.chz AST (native fn sqrt)"
    );
    assert_eq!(graph.modules.last().unwrap().id, graph.entry);
}

// 8b. std.regex keeps the `native` marker (its member values come from `native_members`) and
// the resolver loads the REAL `std/regex.chz` AST — the
// `native struct Match` + `native fn` decls are present (the checker harvests them as the sig
// source, retiring the companion stub + the native_module_sig regex arm). Entry-last invariant holds.
#[test]
fn std_regex_is_file_backed_with_native_marker() {
    let t = TmpDir::new();
    let entry = t.write("main.chz", "import std.regex\nfn main(): print(1)\n");
    let graph = build_graph(&entry).unwrap();
    let m = graph
        .modules
        .iter()
        .find(|m| m.label() == "std.regex")
        .expect("std.regex should be in the graph");
    // The native marker is KEPT (unlike a normal user module) so runtime member dispatch stays
    // name-keyed, and the AST is the REAL file (non-empty).
    assert_eq!(m.native, Some("std.regex"));
    assert!(
        !m.ast.stmts.is_empty(),
        "std.regex must load the real std/regex.chz AST (native struct + native fns)"
    );
    assert!(
        m.ast.stmts.iter().any(|s| matches!(
            &s.kind,
            crate::ast::StmtKind::NativeStruct { name, .. } if name == "Match"
        )),
        "std.regex AST must carry `native struct Match`"
    );
    assert!(
        m.ast
            .stmts
            .iter()
            .any(|s| matches!(&s.kind, crate::ast::StmtKind::Native(d) if d.name == "find")),
        "std.regex AST must carry the `native fn find` decl"
    );
    // Entry-last invariant holds.
    assert_eq!(graph.modules.last().unwrap().id, graph.entry);
}

// Phase 4e — std.encoding/crypto/compression/uuid/time are FILE-BACKED like std.regex: the resolver
// KEEPS the `native` marker (runtime dispatch stays name-keyed via `native_members`) but loads the
// REAL `std/<M>.chz` AST, whose bodyless `native fn` decls are the checker's sig source.
#[test]
fn enc_crypto_uuid_time_are_file_backed_with_native_marker() {
    for (imp, label, a_fn) in [
        ("std.encoding", "std.encoding", "_base64_encode"),
        ("std.crypto", "std.crypto", "_sha256"),
        ("std.compression", "std.compression", "_gzip"),
        ("std.uuid", "std.uuid", "v4"),
        ("std.time", "std.time", "now"),
    ] {
        let t = TmpDir::new();
        let entry = t.write("main.chz", &format!("import {imp}\nfn main(): print(1)\n"));
        let graph = build_graph(&entry).unwrap();
        let m = graph
            .modules
            .iter()
            .find(|m| m.label() == label)
            .unwrap_or_else(|| panic!("{label} should be in the graph"));
        assert_eq!(m.native, Some(label));
        assert!(
            !m.ast.stmts.is_empty(),
            "{label} must load the real std/*.chz AST (native fns)"
        );
        assert!(
            m.ast
                .stmts
                .iter()
                .any(|s| matches!(&s.kind, crate::ast::StmtKind::Native(d) if d.name == a_fn)),
            "{label} AST must carry the `native fn {a_fn}` decl"
        );
    }
}

// 9. find_root_from_dir starts AT the given dir (cwd) and walks up to the chezzi.toml marker.
#[test]
fn find_root_from_dir_walks_up() {
    let t = TmpDir::new();
    t.write("chezzi.toml", "");
    let nested = t.join("sub/deep");
    std::fs::create_dir_all(&nested).unwrap();
    // From a nested dir we find the root.
    let root = find_root_from_dir(&nested).expect("should find root");
    assert_eq!(canonical_or_abs(&root), canonical_or_abs(&t.0));
    // From the root dir itself (the cwd case) we find it without going up.
    let root2 = find_root_from_dir(&t.0).expect("should find root at start dir");
    assert_eq!(canonical_or_abs(&root2), canonical_or_abs(&t.0));
}

// 10. No marker anywhere → None (so the caller can emit a clear "no chezzi.toml" error).
#[test]
fn find_root_from_dir_none_without_marker() {
    let t = TmpDir::new();
    let nested = t.join("a/b");
    std::fs::create_dir_all(&nested).unwrap();
    assert!(
        find_root_from_dir(&nested).is_none(),
        "no marker → None, got Some"
    );
}

// 11. The user's verification concern: entrypoint imports resolve ROOT-relative, not
//     file-relative. A project root with chezzi.toml + entrypoint = "src.main"; src/main.chz
//     imports `lib` (at root) AND `src.utils.common`. All four modules must resolve.
#[test]
fn entrypoint_imports_are_root_relative() {
    let t = TmpDir::new();
    t.write("chezzi.toml", "[project]\nentrypoint = \"src.main\"\n");
    t.write("lib.chz", "fn helper(): print(1)\n");
    t.write(
        "src/main.chz",
        "import lib\nimport src.utils.common\nfn main(): print(1)\n",
    );
    t.write("src/utils/common.chz", "fn shared(): print(1)\n");

    // Resolve the entrypoint exactly like bare `chezzi run` will: dotted "src.main" → file.
    let root = t.0.clone();
    let entry = module_file(&["src".into(), "main".into()], &root, &std_root()).unwrap();
    assert_eq!(
        canonical_or_abs(&entry),
        canonical_or_abs(&t.join("src/main.chz"))
    );

    let graph = build_graph(&entry).unwrap();
    let labels: Vec<String> = graph.modules.iter().map(|m| m.label()).collect();
    // `import lib` resolves to <root>/lib.chz (root-relative, NOT src/lib.chz).
    let lib = graph
        .modules
        .iter()
        .find(|m| m.label() == "lib")
        .expect("lib must resolve");
    assert_eq!(
        canonical_or_abs(&lib.id.0),
        canonical_or_abs(&t.join("lib.chz")),
        "import lib must be root-relative; labels: {labels:?}"
    );
    // `import src.utils.common` resolves to <root>/src/utils/common.chz.
    let common = graph
        .modules
        .iter()
        .find(|m| m.label() == "src.utils.common")
        .expect("src.utils.common must resolve");
    assert_eq!(
        canonical_or_abs(&common.id.0),
        canonical_or_abs(&t.join("src/utils/common.chz")),
        "import src.utils.common must be root-relative; labels: {labels:?}"
    );
    assert!(labels.contains(&"lib".to_string()));
    assert!(labels.contains(&"src.utils.common".to_string()));
    assert_eq!(graph.modules.last().unwrap().id, graph.entry);
}

// 7. A diamond loads the shared module once; deps precede dependents, entry last.
#[test]
fn diamond_loads_each_module_once() {
    let t = TmpDir::new();
    let entry = t.write("main.chz", "import a\nimport b\nfn main(): print(1)\n");
    t.write("a.chz", "import c\nfn fa(): print(1)\n");
    t.write("b.chz", "import c\nfn fb(): print(1)\n");
    t.write("c.chz", "fn fc(): print(1)\n");
    let graph = build_graph(&entry).unwrap();

    let labels: Vec<String> = graph.modules.iter().map(|m| m.label()).collect();
    assert_eq!(
        labels.iter().filter(|l| *l == "c").count(),
        1,
        "c loaded more than once: {labels:?}"
    );

    let pos = |name: &str| labels.iter().position(|l| l == name).unwrap();
    assert!(
        pos("c") < pos("a") && pos("c") < pos("b"),
        "deps before dependents: {labels:?}"
    );
    // Entry is last and has no dotted name.
    assert_eq!(graph.modules.last().unwrap().id, graph.entry);
}

// 12. A pathological acyclic-but-very-deep import chain is a clean diagnostic, not a host
//     stack-overflow / SIGABRT. Tested at an injected tiny `max_depth` (8) over a short on-disk
//     chain so the guard fires with trivial recursion — the real 2000 constant can only be
//     exercised on the 8MB main thread (the test-harness worker stack is far smaller).
fn deep_chain_builder(root: PathBuf, max_depth: usize) -> Builder {
    let packages = PackageSet::single(root.clone());
    Builder {
        project_root: root,
        packages,
        std_root: std_root(),
        visited: HashMap::new(),
        on_stack: Vec::new(),
        order: Vec::new(),
        entry_override: None,
        max_depth,
        file_seq: std::cell::Cell::new(STD_FILE_IDS),
        prelude_named: std::cell::Cell::new(PreludeUse::default()),
        words: std::cell::RefCell::new(HashMap::new()),
        sources: Sources::default(),
    }
}

#[test]
fn deep_chain_guarded_not_crash() {
    let t = TmpDir::new();
    // Linear chain m0 -> m1 -> ... -> m11 (12 modules deep, safe to recurse on any thread).
    for k in 0..11 {
        t.write(
            &format!("m{k}.chz"),
            &format!("import m{}\nfn f(): print(1)\n", k + 1),
        );
    }
    let entry = t.write("m11.chz", "fn f(): print(1)\n");
    let entry_id = ModuleId(canonical_or_abs(&t.join("m0.chz")));
    let mut b = deep_chain_builder(t.0.clone(), 8);
    let err = b
        .visit(&entry_id, &[], None, Span::RUNTIME)
        .expect_err("a 12-deep chain must trip the depth-8 guard");
    assert!(
        err.message.contains("import chain too deep"),
        "got: {}",
        err.message
    );
    let _ = entry; // keep the temp file alive until here
}

// 12b. The depth-guard diagnostic is attributed to the offending import inside the importing
//      module (non-{1,1} span + "in module" prefix), matching cycle/missing-module attribution.
#[test]
fn deep_chain_error_attributes_importer() {
    let t = TmpDir::new();
    for k in 0..11 {
        t.write(
            &format!("m{k}.chz"),
            &format!("import m{}\nfn f(): print(1)\n", k + 1),
        );
    }
    t.write("m11.chz", "fn f(): print(1)\n");
    let entry_id = ModuleId(canonical_or_abs(&t.join("m0.chz")));
    let mut b = deep_chain_builder(t.0.clone(), 8);
    let err = b.visit(&entry_id, &[], None, Span::RUNTIME).unwrap_err();
    // The offending import lives inside a non-entry module, so it carries a module prefix and
    // the span of the `import` statement (line 1 of that module), never the entry's synthetic {1,1}.
    assert!(
        err.message.contains("in module"),
        "depth error must name the importing module, got: {}",
        err.message
    );
    assert_eq!(
        err.span.line, 1,
        "span should be the failing import statement"
    );
    assert!(
        err.module.is_some(),
        "depth error should carry the target dotted label"
    );
}

// TICKET-265 — a std module is decoded once per process and every graph shares the
// result, so its `Span::file` id cannot depend on the graph: two graphs that load `std.cmp`
// in a different order give it the same id and the same AST.
#[test]
fn a_std_module_has_one_file_id_and_one_ast_across_graphs() {
    let t = TmpDir::new();
    let first = t.write(
        "first.chz",
        "import Eq from std.cmp\nfn f[T: Eq](a: T) -> T {\n    return a\n}\n",
    );
    let second = t.write(
        "second.chz",
        "import std.string\nimport std.cmp\nimport Eq from std.cmp\nfn g[T: Eq](a: T) -> T {\n    return a\n}\n",
    );
    let cmp_of = |entry: &Path| {
        let g = build_graph(entry).expect("graph should build");
        g.modules
            .into_iter()
            .find(|m| m.dotted == ["std", "cmp"])
            .expect("std.cmp is in the graph")
    };
    let (a, b) = (cmp_of(&first), cmp_of(&second));
    assert_eq!(a.file, b.file, "std.cmp changed file id between graphs");
    assert_eq!(
        format!("{:?}", a.ast),
        format!("{:?}", b.ast),
        "std.cmp parsed to different ASTs"
    );
    assert_eq!(
        std_parse_count("cmp.chz"),
        0,
        "std.cmp was lexed and parsed at run time"
    );
}

// TICKET-282 — a std import costs about 3.4 ms because every run lexes and parses the embedded
// std source again. The AST comes from a build-time artifact, so a run lexes and parses no std
// file. The test inverts the `== 1` pin in the test above.
#[test]
fn a_std_import_lexes_and_parses_no_std_source_at_run_time() {
    let t = TmpDir::new();
    let entry = t.write(
        "main.chz",
        "import Eq from std.cmp\nfn f[T: Eq](a: T) -> T {\n    return a\n}\n",
    );
    build_graph(&entry).expect("graph should build");
    assert_eq!(
        std_parse_count("cmp.chz"),
        0,
        "std.cmp was lexed and parsed at run time"
    );
}

// W7-49 — `Span::file` is a TABLE KEY component, so the ONE thing that can make the fix silently
// not work is a lex seam that forgets to stamp it, leaving two modules both on `file: 0`. Assert
// the property as a GRAPH-LEVEL invariant over every module (not a spot check): every id is
// non-zero and pairwise distinct, and every span a module's own source lexed to carries that
// module's id. A new resolver lex path that skips the stamp fails this.
#[test]
fn every_module_gets_a_distinct_nonzero_span_file_id() {
    let t = TmpDir::new();
    t.write("chezzi.toml", "[project]\nname = \"g\"\n");
    t.write("a.chz", "fn fa() -> int {\n    return 1\n}\n");
    t.write(
        "b.chz",
        "import a\nfn fb() -> int {\n    return a.fa() + 1\n}\n",
    );
    let entry = t.write(
        "main.chz",
        "import a\nimport b\nfn main() {\n    print(b.fb())\n}\n",
    );

    let g = build_graph(&entry).expect("graph should build");
    assert!(
        g.modules.len() >= 3,
        "expected at least the 3 written modules, got {}",
        g.modules.len()
    );

    let mut seen: HashMap<u32, String> = HashMap::new();
    for lm in &g.modules {
        assert_ne!(
            lm.file,
            0,
            "module {} got the synthesized/standalone sentinel id 0",
            lm.label()
        );
        if let Some(other) = seen.insert(lm.file, lm.label()) {
            panic!(
                "modules {} and {} share span file id {} — the side-table keys alias",
                other,
                lm.label(),
                lm.file
            );
        }
        // Every span this module's own source lexed to carries this module's id.
        for stmt in &lm.ast.stmts {
            if stmt.span.line == 0 {
                continue; // synthesized
            }
            assert_eq!(
                stmt.span.file,
                lm.file,
                "a stmt span in {} carries file {} (module id is {})",
                lm.label(),
                stmt.span.file,
                lm.file
            );
        }
    }
}

// A `from` member holds a slot exactly when its home module lists it: a type holds none.
#[test]
fn a_type_only_from_import_holds_no_slot() {
    let t = TmpDir::new();
    let main = t.write(
        "main.chz",
        "import v, f, abs, S, E, Pr, Count, Deep, deepf from lib2\nimport exit from std.os\nimport Match from std.regex\nimport PI from std.math\nprint(1)\n",
    );
    t.write(
        "lib2.chz",
        "import Deep, deepf from lib3\nv := 1\nfn f() -> int {\n    return 1\n}\nextern \"libc.so.6\" {\n    fn abs(x: int) -> int\n}\nstruct S {\n    a: int\n}\nenum E {\n    A\n}\nprotocol Pr {\n    fn p(self) -> int\n}\ntype Count = int\n",
    );
    t.write(
        "lib3.chz",
        "type Deep = int\nfn deepf() -> int {\n    return 1\n}\n",
    );
    let graph = build_graph(&main).expect("build");
    let binds = graph_global_binds(&graph);
    let entry = graph
        .modules
        .iter()
        .position(|m| m.id == graph.entry)
        .expect("entry");
    let names: Vec<&str> = binds[entry].iter().map(|(n, _)| n.as_str()).collect();
    for held in ["v", "f", "abs", "deepf", "exit", "PI"] {
        assert!(names.contains(&held), "{held} holds a slot: {names:?}");
    }
    for typed in ["S", "E", "Pr", "Count", "Deep", "Match"] {
        assert!(!names.contains(&typed), "{typed} holds no slot: {names:?}");
    }
}

// ---- package mounts (TICKET: package-manager) ----

fn mount_set(t: &TmpDir) -> PackageSet {
    let app = std::fs::canonicalize(t.join("app")).unwrap();
    let dep = std::fs::canonicalize(t.join("dep")).unwrap();
    PackageSet {
        packages: vec![
            Package {
                root: app,
                deps: vec![("foo".to_string(), dep.clone())],
                libraries: Vec::new(),
            },
            Package::single(dep),
        ],
    }
}

#[test]
fn package_alias_resolves_under_dep_root() {
    let t = TmpDir::new();
    let entry = t.write("app/main.chz", "import foo.hello\n");
    t.write("dep/hello.chz", "fn hi() -> int {\n    return 1\n}\n");
    let set = mount_set(&t);
    let root = set.packages[0].root.clone();
    let g = build_graph_with_root_and_packages(&entry, root, set).expect("graph");
    let dep_hello = std::fs::canonicalize(t.join("dep/hello.chz")).unwrap();
    assert!(
        g.modules.iter().any(|m| m.id.0 == dep_hello),
        "modules: {:?}",
        g.modules
            .iter()
            .map(|m| (&m.id.0, &m.dotted))
            .collect::<Vec<_>>()
    );
}

#[test]
fn dependency_imports_its_own_modules_and_dedupes() {
    let t = TmpDir::new();
    let entry = t.write("app/main.chz", "import foo.hello\nimport foo.color\n");
    t.write(
        "dep/hello.chz",
        "import color\nfn hi() -> int {\n    return 1\n}\n",
    );
    t.write("dep/color.chz", "fn c() -> int {\n    return 2\n}\n");
    let set = mount_set(&t);
    let root = set.packages[0].root.clone();
    let g = build_graph_with_root_and_packages(&entry, root, set).expect("graph");
    let color = std::fs::canonicalize(t.join("dep/color.chz")).unwrap();
    assert_eq!(
        g.modules.iter().filter(|m| m.id.0 == color).count(),
        1,
        "the same file reached bare and as foo.color is one module"
    );
}

#[test]
fn a_bare_alias_names_the_module_after_the_alias() {
    let t = TmpDir::new();
    let entry = t.write("app/main.chz", "import tool\n");
    let dep_tool = t.write(
        "dep/tool.chz",
        "fn name() -> str {\n    return \"dep\"\n}\n",
    );
    let app = std::fs::canonicalize(t.join("app")).unwrap();
    let dep = std::fs::canonicalize(t.join("dep")).unwrap();
    let set = PackageSet {
        packages: vec![
            Package {
                root: app.clone(),
                deps: vec![("tool".to_string(), dep.clone())],
                libraries: Vec::new(),
            },
            Package::single(dep.clone()),
        ],
    };
    let g = build_graph_with_root_and_packages(&entry, app, set).expect("graph");
    let dep_tool = std::fs::canonicalize(&dep_tool).unwrap();
    assert!(
        g.modules.iter().any(|m| m.id.0 == dep_tool),
        "a bare alias must load <dep>/<alias>.chz; modules: {:?}",
        g.modules
            .iter()
            .map(|m| (&m.id.0, &m.dotted))
            .collect::<Vec<_>>()
    );
    let sibling = dep.with_extension("chz");
    assert!(
        !g.modules.iter().any(|m| m.id.0 == sibling),
        "a bare alias must not resolve to the sibling {}",
        sibling.display()
    );
}

#[test]
fn transitive_alias_is_not_mounted_in_the_entry_package() {
    let t = TmpDir::new();
    let entry = t.write("app/main.chz", "import b.util\n");
    t.write("dep/util.chz", "fn u() {}\n");
    let set = mount_set(&t);
    let root = set.packages[0].root.clone();
    let err = build_graph_with_root_and_packages(&entry, root, set).unwrap_err();
    assert!(
        err.message.contains("cannot find module 'b.util'"),
        "got: {}",
        err.message
    );
}

#[test]
fn transitive_alias_error_names_the_owning_package() {
    let t = TmpDir::new();
    let entry = t.write("app/main.chz", "import b.util\n");
    t.write("mid/chezzi.toml", "[project]\nname = \"mid\"\n");
    t.write("dep/util.chz", "fn u() {}\n");
    let app = std::fs::canonicalize(t.join("app")).unwrap();
    let mid = std::fs::canonicalize(t.join("mid")).unwrap();
    let dep = std::fs::canonicalize(t.join("dep")).unwrap();
    let set = PackageSet {
        packages: vec![
            Package {
                root: app.clone(),
                deps: vec![("a".to_string(), mid.clone())],
                libraries: Vec::new(),
            },
            Package {
                root: mid,
                deps: vec![("b".to_string(), dep.clone())],
                libraries: Vec::new(),
            },
            Package::single(dep),
        ],
    };
    let err = build_graph_with_root_and_packages(&entry, app, set).unwrap_err();
    assert!(
        err.message
            .contains("'b' is not a direct dependency of this package"),
        "got: {}",
        err.message
    );
    assert!(
        err.message.contains("it is declared by 'a'"),
        "the error names the package that owns the alias; got: {}",
        err.message
    );
}

#[test]
fn alias_beside_a_local_module_is_ambiguous() {
    let t = TmpDir::new();
    let entry = t.write("app/main.chz", "import foo.core\n");
    t.write("app/foo/core.chz", "fn c() {}\n");
    t.write("dep/hello.chz", "fn h() {}\n");
    let set = mount_set(&t);
    let root = set.packages[0].root.clone();
    let err = build_graph_with_root_and_packages(&entry, root, set).unwrap_err();
    assert!(err.message.contains("ambiguous"), "got: {}", err.message);
}

#[test]
fn library_ref_is_rewritten_for_its_package() {
    let t = TmpDir::new();
    let entry = t.write("app/main.chz", "import foo.hello\n");
    t.write(
        "dep/hello.chz",
        "extern \"greet\" {\n    fn greet() -> int\n}\nextern \"libm\" {\n    fn cos(x: float) -> float\n}\n",
    );
    let so = t.write("dep/native/libgreet.so", "");
    let so = std::fs::canonicalize(&so).unwrap();
    let mut set = mount_set(&t);
    set.packages[1]
        .libraries
        .push(("greet".to_string(), so.clone()));
    let root = set.packages[0].root.clone();
    let g = build_graph_with_root_and_packages(&entry, root, set).expect("graph");
    let dep_hello = std::fs::canonicalize(t.join("dep/hello.chz")).unwrap();
    let m = g
        .modules
        .iter()
        .find(|m| m.id.0 == dep_hello)
        .expect("dep module");
    let mut libs = Vec::new();
    for stmt in &m.ast.stmts {
        if let crate::ast::StmtKind::Extern { lib, .. } = &stmt.kind {
            libs.push(lib.clone());
        }
    }
    assert_eq!(
        libs,
        vec![so.to_string_lossy().into_owned(), "libm".to_string()]
    );
}

/// A project with a module, a front file, a relative import and two dependencies, one below the other.
fn packed_project(t: &TmpDir) -> (PathBuf, PackageSet) {
    t.write("app/chezzi.toml", "");
    t.write(
        "app/src/main.chz",
        "import src.shapes\nimport greet.hello\nfn main() { hello.hi() }\n",
    );
    t.write("app/src/shapes/mod.chz", "import .circle\n");
    t.write("app/src/shapes/circle.chz", "import std.math\n");
    t.write("app/lib/greet/hello.chz", "import low.hello\nfn hi() {}\n");
    t.write("low/hello.chz", "fn low() {}\n");
    let root = |rel: &str| std::fs::canonicalize(t.join(rel)).unwrap();
    let (app, greet, low) = (root("app"), root("app/lib/greet"), root("low"));
    let package = |root: &PathBuf, deps: &[(&str, &PathBuf)]| Package {
        deps: deps
            .iter()
            .map(|(a, r)| (a.to_string(), r.to_path_buf()))
            .collect(),
        ..Package::single(root.clone())
    };
    let packages = vec![
        package(&app, &[("greet", &greet)]),
        package(&greet, &[("low", &low)]),
        package(&low, &[]),
    ];
    (app, PackageSet { packages })
}

#[test]
fn a_bundle_has_made_up_paths_and_survives_its_bytes() {
    let t = TmpDir::new();
    let (app, packages) = packed_project(&t);
    let entry = app.join("src/main.chz");
    let graph = build_graph_with_root_and_packages(&entry, app, packages).unwrap();
    // The text that the graph has read is packed, not the one that the file has now.
    t.write("app/src/shapes/circle.chz", "saved during the build");
    let bundle = Bundle::of(&graph, Some("main")).unwrap();

    assert_eq!(bundle.entry, Path::new("src/main.chz"));
    let roots: Vec<_> = bundle
        .packages
        .packages
        .iter()
        .map(|p| p.root.to_str().unwrap())
        .collect();
    assert_eq!(roots, ["", "greet@1", "low@2"]);
    assert_eq!(
        bundle.packages.packages[1].dep("low"),
        Some(Path::new("low@2"))
    );
    let text = String::from_utf8(bundle.to_bytes()).unwrap_or_default();
    for want in [
        "src/shapes/mod.chz",
        "src/shapes/circle.chz",
        "greet@1/hello.chz",
        "low@2/hello.chz",
        "import std.math",
    ] {
        assert!(text.contains(want), "{want} in {text:?}");
    }
    assert!(
        !text.contains(t.0.to_str().unwrap()),
        "a path of this machine: {text:?}"
    );
    assert!(!text.contains("saved during the build"), "{text:?}");

    let bytes = bundle.to_bytes();
    assert_eq!(Bundle::from_bytes(&bytes).as_ref(), Some(&bundle));
    // Any cut, and one byte more, is no bundle.
    for n in 0..bytes.len() {
        assert_eq!(Bundle::from_bytes(&bytes[..n]), None, "cut at {n}");
    }
    assert_eq!(Bundle::from_bytes(&[&bytes[..], b"x"].concat()), None);
    // A changed byte may give another text, but never a panic.
    for i in 0..bytes.len() {
        let mut changed = bytes.clone();
        changed[i] ^= 0xff;
        let _ = Bundle::from_bytes(&changed);
    }
}

#[test]
fn a_module_that_a_bundle_cannot_hold_is_an_error() {
    let t = TmpDir::new();
    let (app, mut packages) = packed_project(&t);
    let entry = app.join("src/main.chz");
    let build = |packages: &PackageSet| {
        let graph =
            build_graph_with_root_and_packages(&entry, app.clone(), packages.clone()).unwrap();
        Bundle::of(&graph, None).unwrap_err()
    };
    packages.packages[1].libraries = vec![("g".to_string(), PathBuf::from("/x/libg.so"))];
    assert_eq!(
        build(&packages),
        "the dependency 'greet' ships the shared library 'g' (/x/libg.so), and a built program cannot hold one"
    );
    packages.packages[1].libraries.clear();
    #[cfg(unix)]
    {
        // `low` is a dependency: `chezzi run` reads its linked file as one of the project.
        t.write("other.chz", "");
        std::fs::remove_file(t.join("low/hello.chz")).unwrap();
        std::os::unix::fs::symlink(t.join("other.chz"), t.join("low/hello.chz")).unwrap();
        let err = build(&packages);
        assert!(err.contains("other.chz is outside of its package"), "{err}");
    }
}
