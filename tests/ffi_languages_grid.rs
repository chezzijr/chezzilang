//! `std.ffi` against a library written in each language that can export C functions. One Chezzi program
//! (`tests/fixtures/ffi_languages/main.chz`) uses every function and type of `std.ffi`, and prints the
//! same text for every library. To add a language: write the interface of `lib.h` in it, and add a test
//! with its build command. Skips loudly (`SKIP ffi_languages_grid: ...`) when the compiler is missing.
#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::support::tmp_dir::TmpDir;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/ffi_languages")
        .join(name)
}

fn read(name: &str) -> String {
    std::fs::read_to_string(fixture(name)).unwrap()
}

/// Builds `source` with `compiler`, then runs each of `programs` against the library.
fn check(compiler: &str, flags: &[&str], source: &str, programs: &[&str]) {
    if Command::new(compiler).arg("--version").output().is_err() {
        eprintln!("SKIP ffi_languages_grid: {compiler} not found");
        return;
    }
    let t = TmpDir::new();
    t.write("chezzi.toml", &read("chezzi.toml"));
    let built = Command::new(compiler)
        .args(flags)
        .arg("-o")
        .arg(t.join("libdemo.so"))
        .arg(fixture(source))
        .output()
        .unwrap();
    assert!(
        built.status.success(),
        "{compiler} failed on {source}:\n{}",
        String::from_utf8_lossy(&built.stderr)
    );
    for program in programs {
        let entry = t.write(&format!("{program}.chz"), &read(&format!("{program}.chz")));
        let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
            .arg("run")
            .arg(entry)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success(),
            "{program}.chz with {source}: {}\n{stderr}",
            out.status
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            read(&format!("{program}.expected")),
            "{program}.chz with {source}; stderr:\n{stderr}"
        );
    }
}

#[test]
fn c() {
    check("cc", &["-shared", "-fPIC"], "lib.c", &["main", "variadic"]);
}

#[test]
fn cpp() {
    check(
        "c++",
        &["-shared", "-fPIC"],
        "lib.cpp",
        &["main", "variadic"],
    );
}

/// Without `variadic`: stable Rust cannot define a C variadic function.
#[test]
fn rust() {
    check(
        "rustc",
        &["--edition", "2024", "--crate-type", "cdylib"],
        "lib.rs",
        &["main"],
    );
}

/// The program calls every public function that `std/ffi.chz` declares, as `ffi.<name>(`, and names every
/// type.
#[test]
fn the_program_uses_all_of_std_ffi() {
    let std_ffi =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("std/ffi.chz")).unwrap();
    let main = read("main.chz");
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let name = |l: &str| l.split(|c| !word(c)).next().unwrap().to_string();
    let mut uses = Vec::new();
    for l in std_ffi.lines() {
        let l = l.strip_prefix("native ").unwrap_or(l);
        if let Some(f) = l.strip_prefix("fn ").filter(|f| !f.starts_with('_')) {
            let call = format!("ffi.{}(", name(f));
            uses.push((main.contains(&call), call));
        } else if let Some(t) = l.strip_prefix("type ").map(name) {
            let used = main
                .lines()
                .filter(|l| !l.starts_with("import"))
                .any(|l| l.split(|c| !word(c)).any(|w| w == t));
            uses.push((used, t));
        }
    }
    assert!(uses.len() > 60, "found only {uses:?}");
    let missing: Vec<_> = uses.iter().filter(|u| !u.0).map(|u| &u.1).collect();
    assert!(
        missing.is_empty(),
        "tests/fixtures/ffi_languages/main.chz does not use {missing:?}"
    );
}
