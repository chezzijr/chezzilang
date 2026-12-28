//! One shared header for many generated programs imports more than each program uses, and an unused
//! import warns. Include it with `#[path = "support/needed_imports.rs"] mod needed_imports;`.

/// `src` without the imported names that stand nowhere else in it. A line that loses all its names
/// stays as an empty line, so every line number is as before.
pub fn needed_imports(src: &str) -> String {
    let is_import = |l: &str| l.starts_with("import ");
    let rest: Vec<&str> = src
        .lines()
        .filter(|l| !is_import(l))
        .flat_map(|l| l.split(|c: char| !c.is_alphanumeric() && c != '_'))
        .collect();
    let needed = |bind: &str| {
        let name = bind.rsplit([' ', '.']).next().unwrap_or(bind);
        rest.contains(&name)
    };
    let mut out = String::new();
    for line in src.lines() {
        match line.strip_prefix("import ") {
            None => out.push_str(line),
            Some(import) => {
                let (names, from) = match import.split_once(" from ") {
                    Some((names, path)) => (names, format!(" from {path}")),
                    None => (import, String::new()),
                };
                let kept: Vec<&str> = names.split(", ").filter(|n| needed(n)).collect();
                if !kept.is_empty() {
                    out.push_str(&format!("import {}{from}", kept.join(", ")));
                }
            }
        }
        out.push('\n');
    }
    out
}
