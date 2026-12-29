//! Every ```chezzi fence in the chapters `chezzi docs` bundles is copy-pasted by an LLM reading that
//! bundle, so it must lex, and it must pass `chezzi check` as a file of its own. A fence that cannot
//! (it uses names from the text around it, or it shows an error) says so: ```chezzi fragment. The
//! mark is itself checked: a fragment that passes `chezzi check` must lose it, so the mark never
//! hides a good sample. The file list comes from `src/main.rs`'s `DOC_TOPICS` `include_str!` calls,
//! not a hardcoded list, so a new bundled topic is covered automatically. `tokenize` stops at the
//! first error in a fence, so one fence reports at most one lex failure per run.

use std::fs;
use std::process::Command;

#[path = "support/spread.rs"]
mod spread;
#[path = "support/tmp_dir.rs"]
mod tmp_dir;
use tmp_dir::TmpDir;

/// Doc paths bundled by `chezzi docs`, derived from `src/main.rs`'s `DOC_TOPICS` entries
/// (`include_str!("../docs/reference/<topic>/<chapter>.md")`), so the guard tracks the real bundle
/// without a hand-maintained list.
fn doc_paths() -> Vec<String> {
    let src = fs::read_to_string("src/main.rs").unwrap_or_else(|e| panic!("read src/main.rs: {e}"));
    let needle = "include_str!(\"../docs/";
    let mut paths = Vec::new();
    let mut rest = src.as_str();
    while let Some(idx) = rest.find(needle) {
        rest = &rest[idx + needle.len()..];
        let end = rest
            .find("\")")
            .unwrap_or_else(|| panic!("unterminated include_str! path"));
        paths.push(format!("docs/{}", &rest[..end]));
        rest = &rest[end..];
    }
    paths
}

/// Every chapter file under `docs/reference/<topic>/` is bundled, so a new or renamed chapter that
/// `DOC_TOPICS` misses fails here instead of vanishing from `chezzi docs`.
#[test]
fn every_reference_chapter_is_bundled() {
    let paths = doc_paths();
    let mut chapters = Vec::new();
    for topic in fs::read_dir("docs/reference").unwrap() {
        let topic = topic.unwrap().path();
        if !topic.is_dir() {
            continue;
        }
        for chapter in fs::read_dir(&topic).unwrap() {
            let chapter = chapter.unwrap().path();
            if chapter.extension().is_some_and(|x| x == "md") {
                chapters.push(chapter.display().to_string());
            }
        }
    }
    assert!(chapters.len() > 20, "found only {chapters:?}");
    // `chezzi docs` prints each topic's chapters in the order DOC_TOPICS lists them, so the list
    // must group each folder and keep its file-name order.
    let mut ordered = paths.clone();
    ordered.sort();
    let dirs: Vec<&str> = paths
        .iter()
        .map(|p| p.rsplit_once('/').unwrap().0)
        .collect();
    let mut grouped = dirs.clone();
    grouped.dedup();
    let mut unique = grouped.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(
        grouped.len(),
        unique.len(),
        "a topic's chapters are split up in DOC_TOPICS: {paths:?}"
    );
    for dir in &unique {
        let in_dir: Vec<&String> = paths
            .iter()
            .filter(|p| p.starts_with(&format!("{dir}/")))
            .collect();
        let sorted: Vec<&String> = ordered
            .iter()
            .filter(|p| p.starts_with(&format!("{dir}/")))
            .collect();
        assert_eq!(
            in_dir, sorted,
            "{dir}: DOC_TOPICS lists chapters out of file-name order"
        );
    }
    let missing: Vec<&String> = chapters.iter().filter(|c| !paths.contains(c)).collect();
    assert!(
        missing.is_empty(),
        "chapters not in src/main.rs DOC_TOPICS: {missing:?}"
    );
    let stale: Vec<&String> = paths.iter().filter(|p| !chapters.contains(p)).collect();
    assert!(
        stale.is_empty(),
        "DOC_TOPICS names files outside docs/reference/<topic>/: {stale:?}"
    );
}

/// One ```chezzi fence of a doc.
struct Fence {
    path: String,
    /// 1-indexed line of the block's first line.
    start: usize,
    block: String,
    /// Marked ```chezzi fragment: it does not pass `chezzi check` on its own.
    fragment: bool,
}

fn chezzi_fences() -> Vec<Fence> {
    let mut fences = Vec::new();
    for path in doc_paths() {
        let text = fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {path}: {e}"));
        let mut lines = text.lines().enumerate();
        while let Some((i, line)) = lines.next() {
            let Some(info) = line.trim().strip_prefix("```") else {
                continue;
            };
            let mut block = String::new();
            let mut closed = false;
            for (_, l) in lines.by_ref() {
                if l.trim() == "```" {
                    closed = true;
                    break;
                }
                // An opener inside a fence: the fence above it never closed, and would hide it.
                assert!(
                    !l.trim().starts_with("```chezzi"),
                    "{path}:{}: this fence is not closed",
                    i + 1
                );
                block.push_str(l);
                block.push('\n');
            }
            assert!(closed, "{path}:{}: this fence is not closed", i + 1);
            let fragment = match info {
                "chezzi" => false,
                "chezzi fragment" => true,
                other => {
                    assert!(
                        !other.starts_with("chezzi"),
                        "{path}:{}: unknown fence mark '{other}'",
                        i + 1
                    );
                    continue;
                }
            };
            fences.push(Fence {
                path: path.clone(),
                start: i + 2,
                block,
                fragment,
            });
        }
    }
    fences
}

#[test]
fn every_chezzi_fence_in_docs_lexes() {
    let mut failures = Vec::new();
    for Fence {
        path, start, block, ..
    } in chezzi_fences()
    {
        if let Err(e) = chezzi::lexer::tokenize(&block) {
            let line = start + e.line - 1;
            failures.push(format!("{path}:{line}: {e} (fence at {path}:{start})"));
        }
    }
    assert!(
        failures.is_empty(),
        "chezzi fences that fail to lex:\n{}",
        failures.join("\n")
    );
}

#[test]
fn every_chezzi_fence_in_docs_checks_or_is_a_fragment() {
    let fences = chezzi_fences();
    let whole = fences.iter().filter(|f| !f.fragment).count();
    assert!(whole > 100, "only {whole} whole samples found");
    let dir = TmpDir::new();
    let failures = spread::spread_cells(4, fences.len(), |i| {
        let f = &fences[i];
        let file = dir.write(&format!("sample{i}.chz"), &f.block);
        let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
            .arg("check")
            .arg(&file)
            .output()
            .unwrap();
        let at = format!("{}:{}", f.path, f.start);
        match (out.status.success(), f.fragment) {
            (true, false) | (false, true) => vec![],
            (true, true) => vec![format!(
                "{at}: passes `chezzi check`, so remove its `fragment` mark"
            )],
            (false, false) => vec![format!(
                "{at}: fails `chezzi check`; fix it, or mark the fence ```chezzi fragment if it needs \
                 names from the text around it or shows an error\n{}",
                String::from_utf8_lossy(&out.stderr)
            )],
        }
    });
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
