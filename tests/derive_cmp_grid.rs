//! `Comparable` derive grid: a struct or enum that LISTS `Comparable` and writes no `compare` derives
//! a lexicographic one from its fields or payloads. A member that is not `Comparable` is rejected AT
//! THE FIELD, and a custom `eq` without a custom `compare` is refused.

use std::process::Command;

#[derive(Clone, Copy)]
enum Want {
    Ok,
    Err(&'static str),
}

fn chezzi(src: &str, tag: &str) -> (bool, String) {
    let dir = std::env::temp_dir().join(format!("chezzi-derive-cmp-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{tag}.chz"));
    std::fs::write(&path, src).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .arg("check")
        .arg(&path)
        .output()
        .expect("run chezzi check");
    let _ = std::fs::remove_file(&path);
    (
        out.status.success(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

const HEAD: &str = "import Comparable from std.cmp\n";

#[test]
fn derive_cmp_grid() {
    let mut bad = Vec::new();
    for (tag, src, want) in [
        (
            "ok_struct",
            format!(
                "{HEAD}struct V(Comparable) {{\n    x: int\n    y: int\n}}\nprint(V(1, 2) < V(1, 3))\n"
            ),
            Want::Ok,
        ),
        (
            "ok_float",
            format!("{HEAD}struct V(Comparable) {{\n    x: float\n}}\nprint(V(1.5) < V(2.5))\n"),
            Want::Ok,
        ),
        (
            "ok_list_field",
            format!(
                "{HEAD}struct V(Comparable) {{\n    xs: List[int]\n}}\nprint(V([1]) < V([2]))\n"
            ),
            Want::Ok,
        ),
        (
            "ok_bounded_generic",
            format!(
                "{HEAD}struct V[T: Comparable](Comparable) {{\n    v: T\n}}\nprint(V(1) < V(2))\n"
            ),
            Want::Ok,
        ),
        (
            "reject_optional",
            format!("{HEAD}struct V(Comparable) {{\n    x: int?\n}}\nprint(V(?1) < V(?2))\n"),
            Want::Err("field 'x' is not Comparable"),
        ),
        (
            "reject_unbounded_generic",
            format!("{HEAD}struct V[T](Comparable) {{\n    v: T\n}}\nprint(V(1) < V(2))\n"),
            Want::Err("field 'v' is not Comparable"),
        ),
        (
            "ok_enum",
            format!("{HEAD}enum V(Comparable) {{\n    A(int)\n    B\n}}\nprint(V.A(1) < V.B)\n"),
            Want::Ok,
        ),
        (
            "reject_enum_payload",
            format!("{HEAD}enum V(Comparable) {{\n    A(int?)\n    B\n}}\nprint(1)\n"),
            Want::Err("variant 'A' payload 0 is not Comparable"),
        ),
        (
            "reject_enum_custom_eq",
            format!(
                "{HEAD}enum V(Comparable) {{\n    A\n    fn eq(self, other: V) -> bool {{\n        return true\n    }}\n}}\nprint(1)\n"
            ),
            Want::Err("but writes `eq`"),
        ),
        (
            "reject_custom_eq",
            format!(
                "{HEAD}struct V(Comparable) {{\n    x: int\n    fn eq(self, other: V) -> bool {{\n        return self.x == other.x\n    }}\n}}\nprint(V(1) < V(2))\n"
            ),
            Want::Err("a custom `eq` needs a custom `compare`"),
        ),
        (
            "ok_custom_eq_and_compare",
            format!(
                "{HEAD}struct V(Comparable) {{\n    x: int\n    fn eq(self, other: V) -> bool {{\n        return self.x == other.x\n    }}\n    fn compare(self, other: V) -> int {{\n        return self.x.compare(other.x)\n    }}\n}}\nprint(V(1) < V(2))\n"
            ),
            Want::Ok,
        ),
    ] {
        let (ok, text) = chezzi(&src, tag);
        let right = match want {
            Want::Ok => ok,
            Want::Err(needle) => !ok && text.contains(needle),
        };
        if !right {
            bad.push(format!(
                "[{tag}] want {:?}, got ok={ok}\n{text}\n--- src ---\n{src}",
                match want {
                    Want::Ok => "ok",
                    Want::Err(n) => n,
                }
            ));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}
