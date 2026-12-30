//! Which test program holds each `tests/*.rs` file. `Cargo.toml` turns cargo's own search off
//! (`autotests = false`), so a file that no program includes would silently never run.

use std::fs;

/// The names of the `.rs` files in `dir`, without the extension, in order.
fn stems(dir: &str) -> Vec<String> {
    let mut out: Vec<String> = fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("read {dir}: {e}"))
        .map(|entry| entry.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "rs"))
        .map(|p| p.file_stem().unwrap().to_str().unwrap().to_string())
        .collect();
    out.sort();
    out
}

fn manifest_has(manifest: &str, path: &str) -> bool {
    manifest
        .lines()
        .any(|l| l.trim() == format!("path = \"{path}\""))
}

#[test]
fn every_test_file_is_in_exactly_one_program() {
    let manifest = fs::read_to_string("Cargo.toml").expect("read Cargo.toml");
    let mut wrong = Vec::new();
    let mut includes = Vec::new();
    for program in stems("tests/programs") {
        let path = format!("tests/programs/{program}.rs");
        if !manifest_has(&manifest, &path) {
            wrong.push(format!("{path} has no [[test]] entry in Cargo.toml"));
        }
        let text = fs::read_to_string(&path).unwrap();
        for line in text.lines() {
            if let Some(file) = line
                .strip_prefix("#[path = \"../")
                .and_then(|rest| rest.strip_suffix(".rs\"]"))
            {
                includes.push((file.to_string(), program.clone()));
            }
        }
    }
    for file in stems("tests") {
        let mut programs: Vec<&str> = includes
            .iter()
            .filter(|(f, _)| *f == file)
            .map(|(_, p)| p.as_str())
            .collect();
        if manifest_has(&manifest, &format!("tests/{file}.rs")) {
            programs.push("its own [[test]] entry");
        }
        match programs.as_slice() {
            [_] => {}
            [] => wrong.push(format!(
                "tests/{file}.rs never runs: add `#[path = \"../{file}.rs\"] mod {file};` to the \
                 program under tests/programs/ whose first line names its topic"
            )),
            many => wrong.push(format!("tests/{file}.rs is in {}", many.join(" and "))),
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
