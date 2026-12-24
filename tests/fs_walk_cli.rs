//! `fs.walk` and a `**` in `fs.glob` on a tree deeper than the process may have open files. A real
//! process: the limit is one of the whole process.
#![cfg(unix)]

use std::process::Command;

#[path = "support/tmp_dir.rs"]
mod tmp_dir;

use tmp_dir::TmpDir;

/// Both skip a directory they cannot open, so a walk that kept one file open per level would return
/// a part of the tree with no error.
#[test]
fn a_tree_deeper_than_the_open_file_limit_is_complete() {
    let dir = TmpDir::new();
    let deep = dir.join(&format!("t{}", "/d".repeat(100)));
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::write(deep.join("f"), "").unwrap();
    let entry = dir.write(
        "main.chz",
        "import std.fs\nprint(fs.walk(\"t\").unwrap().len())\nprint(fs.walk(\"t\", strict=true).unwrap().len())\nprint(fs.glob(\"t/**/f\").unwrap().len())\n",
    );
    let out = Command::new("sh")
        .args(["-c", "ulimit -n 64 && exec \"$0\" run \"$1\""])
        .arg(env!("CARGO_BIN_EXE_chezzi"))
        .arg(entry)
        .current_dir(dir.join("."))
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stderr), "");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "101\n101\n1\n");
}
