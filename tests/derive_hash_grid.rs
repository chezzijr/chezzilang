//! `Hashable` derive grid: a struct or enum that LISTS `Hashable` and writes no `hash` derives one
//! from its fields or payloads. A member that is not `Hashable` is rejected AT THE FIELD, and a custom
//! `eq` without a custom `hash` is refused (the derived hash would disagree with the custom equality).

use std::process::Command;

#[derive(Clone, Copy)]
enum Want {
    Ok,
    Err(&'static str),
}

fn chezzi(src: &str, tag: &str) -> (bool, String) {
    let dir = std::env::temp_dir().join(format!("chezzi-derive-hash-{}", std::process::id()));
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

const HEAD: &str = "import Hashable from std.cmp\n";

#[test]
fn derive_hash_grid() {
    let mut bad = Vec::new();
    for (tag, src, want) in [
        (
            "ok_struct",
            format!("{HEAD}struct U(Hashable) {{\n    id: int\n}}\nprint(U(1).hash())\n"),
            Want::Ok,
        ),
        (
            "ok_tuple",
            format!(
                "{HEAD}struct U(Hashable) {{\n    t: (int, str)\n}}\nprint(U((1, \"a\")).hash())\n"
            ),
            Want::Ok,
        ),
        (
            "ok_bounded_generic",
            format!("{HEAD}struct U[T: Hashable](Hashable) {{\n    v: T\n}}\nprint(U(1).hash())\n"),
            Want::Ok,
        ),
        (
            "reject_float",
            format!("{HEAD}struct U(Hashable) {{\n    x: float\n}}\nprint(U(1.5).hash())\n"),
            Want::Err("field 'x' is not Hashable"),
        ),
        (
            "reject_list",
            format!("{HEAD}struct U(Hashable) {{\n    x: List[int]\n}}\nprint(U([1]).hash())\n"),
            Want::Err("field 'x' is not Hashable"),
        ),
        (
            "reject_optional",
            format!("{HEAD}struct U(Hashable) {{\n    x: int?\n}}\nprint(U(?1).hash())\n"),
            Want::Err("field 'x' is not Hashable"),
        ),
        (
            "reject_unbounded_generic",
            format!("{HEAD}struct U[T](Hashable) {{\n    v: T\n}}\nprint(U(1).hash())\n"),
            Want::Err("field 'v' is not Hashable"),
        ),
        (
            "ok_enum",
            format!("{HEAD}enum U(Hashable) {{\n    A(int)\n    B\n}}\nprint(U.A(1).hash())\n"),
            Want::Ok,
        ),
        (
            "reject_enum_payload",
            format!("{HEAD}enum U(Hashable) {{\n    A(List[int])\n    B\n}}\nprint(1)\n"),
            Want::Err("variant 'A' payload 0 is not Hashable"),
        ),
        (
            "reject_enum_custom_eq",
            format!(
                "{HEAD}enum U(Hashable) {{\n    A\n    fn eq(self, other: U) -> bool {{\n        return true\n    }}\n}}\nprint(1)\n"
            ),
            Want::Err("but writes `eq`"),
        ),
        (
            "reject_custom_eq",
            format!(
                "{HEAD}struct U(Hashable) {{\n    x: int\n    fn eq(self, other: U) -> bool {{\n        return self.x == other.x\n    }}\n}}\nprint(U(1).hash())\n"
            ),
            Want::Err("a custom `eq` needs a custom `hash`"),
        ),
        (
            "ok_custom_eq_and_hash",
            format!(
                "{HEAD}struct U(Hashable) {{\n    x: int\n    fn eq(self, other: U) -> bool {{\n        return self.x == other.x\n    }}\n    fn hash(self) -> int {{\n        return self.x\n    }}\n}}\nprint(U(1).hash())\n"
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
