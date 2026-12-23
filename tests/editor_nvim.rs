//! The Neovim runtime files in `editors/nvim`, driven through a headless `nvim`. The cases are in
//! `support/editor_nvim.lua`: each sends keys to a `.chz` buffer and compares the whole buffer.
//! `smartindent` is on, because it is the user setting that moved a typed `#` to column 0.

use std::path::Path;
use std::process::Command;

#[test]
fn comments_and_indentation() {
    if Command::new("nvim").arg("--version").output().is_err() {
        eprintln!("SKIPPED: no `nvim` on PATH");
        return;
    }
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"));
    let out = Command::new("nvim")
        .args(["--clean", "--headless", "--cmd", "set smartindent"])
        .arg("--cmd")
        .arg(format!("set rtp^={}", repo.join("editors/nvim").display()))
        .arg("nvim_case.chz")
        .arg("-c")
        .arg(format!(
            "luafile {}",
            repo.join("tests/support/editor_nvim.lua").display()
        ))
        .args(["-c", "qa!"])
        .output()
        .expect("nvim runs");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains(" failed=0\n"),
        "{text}{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
