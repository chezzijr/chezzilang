//! JIT tests of `Map` and `Set`: the methods and `in` stay in compiled code, and an `int` or `str` key is
//! found there (`jit_map.rs`). A child of `jit_tests.rs`, whose helpers it uses.

use super::*;

/// Each `Map` and `Set` operation with a flat key, and `in`, runs in a loop that never leaves compiled
/// code: no op of the loop is a planned exit, and no op deopts.
#[test]
fn map_and_set_methods_stay_compiled() {
    let map = "m: Map[int, int]";
    let set = "s: Set[int]";
    let strs = "m: Map[str, int]";
    let rows = [
        ("Map.get", map, "if m.get(i % 8) != no { t += 1 }", "500"),
        (
            "Map.contains",
            map,
            "if m.contains(i % 8) { t += 1 }",
            "500",
        ),
        ("k in Map", map, "if i % 8 in m { t += 1 }", "500"),
        (
            "Map.insert",
            map,
            "if m.insert(i, i) == no { t += 1 }",
            "996",
        ),
        ("Map.remove", map, "if m.remove(i) != no { t += 1 }", "4"),
        ("Map.len", map, "t += m.len()", "4000"),
        ("m[k] = v", map, "m[i % 8] = i", "0"),
        ("m[k] += v", map, "m[i % 4] += i", "0"),
        (
            "str Map.get",
            strs,
            "if m.get(\"a\") != no { t += 1 }",
            "1000",
        ),
        (
            "str Map.contains",
            strs,
            "if m.contains(\"b\") { t += 1 }",
            "0",
        ),
        ("str k in Map", strs, "if \"a\" in m { t += 1 }", "1000"),
        (
            "str Map.insert",
            strs,
            "if m.insert(\"k{i}\", i) == no { t += 1 }",
            "1000",
        ),
        (
            "Set.contains",
            set,
            "if s.contains(i % 8) { t += 1 }",
            "500",
        ),
        ("x in Set", set, "if i % 8 in s { t += 1 }", "500"),
        ("Set.insert", set, "if s.insert(i) { t += 1 }", "996"),
        ("Set.remove", set, "if s.remove(i) { t += 1 }", "4"),
        ("Set.len", set, "t += s.len()", "4000"),
        (
            "x in List",
            "xs: List[int]",
            "if i % 8 in xs { t += 1 }",
            "500",
        ),
        ("x in str", "a: str", "if \"bc\" in a { t += 1 }", "1000"),
    ];
    for (row, param, body, want) in rows {
        let arg = match param {
            p if p == map => "{0: 1, 1: 2, 2: 3, 3: 4}",
            p if p == strs => "{\"a\": 1}",
            p if p == set => "{0, 1, 2, 3}",
            "xs: List[int]" => "[0, 1, 2, 3]",
            "a: str" => "\"abcd\"",
            other => panic!("no argument for {other}"),
        };
        let src = format!(
            "\
fn op({param}, n: int, no: int?) -> int {{
    t := 0
    i := 0
    while i < n {{
        {body}
        i += 1
    }}
    return t
}}

print(op({arg}, 1000, None))
"
        );
        let (vm, out) = both(&src);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            format!("{want}\n"),
            "{row}"
        );
        let op = vm.program.protos.iter().find(|p| p.name == "op").unwrap();
        // The loop ends at its backward jump; the ops after it never run in a pass.
        let is_back = |(ip, op): (usize, &Op)| matches!(op, Op::Jump(t) if *t <= ip);
        let end = op.code.iter().enumerate().position(is_back).unwrap();
        let exits: Vec<&Op> = op.code[..end]
            .iter()
            .filter(|op| !matches!(op_class(op), OpClass::Native))
            .collect();
        assert!(exits.is_empty(), "{row}: planned exits {exits:?}");
        let (_, runs, bails, _) = counters(&vm);
        assert!(runs > 0, "{row}: op did not run compiled");
        assert_eq!(bails, 0, "{row}: deopts");
    }
}

/// A receiver, needle or key whose `contains`, `hash` or `eq` is user code leaves compiled code before
/// it runs, so each hook prints once. A fault of `in` is the interpreter's own.
#[test]
fn a_membership_hook_runs_once() {
    let src = "\
import Eq, Hashable from std.cmp
import Contains from std.ops

struct K(Eq, Hashable) {
    n: int

    fn hash(self) -> int {
        print(\"hash {self.n}\")
        return 7
    }

    fn eq(self, other: K) -> bool {
        print(\"eq {self.n} {other.n}\")
        return self.n == other.n
    }
}

struct Bag(Contains[int]) {
    n: int

    fn contains(self, item: int) -> bool {
        print(\"bag {item}\")
        return item == self.n
    }
}

fn op(m: Map[K, int], s: Set[K], xs: List[K], b: Bag, k: K) -> int {
    t := 0
    if k in m { t += 1 }
    if m.contains(k) { t += 10 }
    if m.get(k) != None { t += 100 }
    if k in s { t += 1000 }
    if s.insert(k) { t += 10000 }
    if k in xs { t += 100000 }
    if 5 in b { t += 1000000 }
    if m.insert(k, 3) == None { t += 10000000 }
    if m.remove(k) == None { t += 100000000 }
    return t
}

fn main() {
    a, b := (K(1), K(2))
    print(op({a: 1, b: 2}, {a}, [a, b], Bag(5), b))
}

main()
";
    assert!(compiles(src, "op"), "op is not compiled");
    let (_, out) = both(src);
    let out = String::from_utf8(out).unwrap();
    assert!(out.ends_with("\n1110111\n"), "{out}");

    let src = "\
fn op(b: bytes, n: int) -> bool {
    return n in b
}

print(op(b\"abc\", 98))
print(op(b\"abc\", 300))
";
    let (interpreted, _) = run_err(src, false);
    assert!(interpreted.is_some(), "a byte over 255 must fault");
    assert_eq!(run_err(src, true).0, interpreted);
}

/// A read, an overwrite and a membership test of an `int` key that is there call no helper.
#[test]
#[cfg(target_arch = "x86_64")]
fn an_int_key_lookup_calls_no_helper() {
    for body in [
        "t += m[i % 50]",
        "m[i % 50] = i",
        "m[i % 50] += 1",
        "if i % 50 in m { t += 1 }",
        "if m.contains(i % 50) { t += 1 }",
        "if m.get(i % 50) != no { t += 1 }",
        "if i % 50 in s { t += 1 }",
        "if s.contains(i % 50) { t += 1 }",
        "t += i * (m[i % 50] + m[i % 7])",
    ] {
        let src = |n: usize| {
            format!(
                "\
fn f(n: int, m: Map[int, int], s: Set[int], no: int?) -> int {{
    t := 0
    i := 0
    while i < n {{
        {body}
        i += 1
    }}
    return t + m.len() + s.len()
}}

fn main() {{
    m: Map[int, int] = {{}}
    s: Set[int] = Set()
    for i in 0..50 {{
        m[i] = i * 3
        s.insert(i)
    }}
    print(f({n}, m, s, None))
}}

main()
"
            )
        };
        assert_eq!(
            access_calls(&src(100)),
            access_calls(&src(1100)),
            "{body} calls a helper in the loop"
        );
    }
}

/// A membership test of a key that is not there, because it was removed, calls no helper: an `int`, a short
/// `str` and a `str` over the inline limit. An empty map or set too.
#[test]
#[cfg(target_arch = "x86_64")]
fn a_missing_key_lookup_calls_no_helper() {
    for (ty, key) in [
        ("int", "i"),
        ("str", "\"key {i}\""),
        ("str", "\"a key with more than 22 bytes {i}\""),
    ] {
        for body in [
            "if k in m { t += 1 }",
            "if m.contains(k) { t += 1 }",
            "if k in s { t += 1 }",
            "if s.contains(k) { t += 1 }",
            "if k in no_m { t += 1 }",
            "if k in no_s { t += 1 }",
            "t += no_m.get(k) ?? 0",
        ] {
            let src = |n: usize| {
                format!(
                    "\
fn f(n: int, m: Map[{ty}, int], s: Set[{ty}], no_m: Map[{ty}, int], no_s: Set[{ty}], ks: List[{ty}]) -> int {{
    t := 0
    i := 0
    while i < n {{
        k := ks[i % 50]
        {body}
        i += 1
    }}
    return t
}}

fn main() {{
    m: Map[{ty}, int] = {{}}
    s: Set[{ty}] = Set()
    ks: List[{ty}] = []
    for i in 0..100 {{
        m[{key}] = i
        s.insert({key})
        if i >= 50 {{ ks.push({key}) }}
    }}
    for k in ks {{
        _ := m.remove(k)
        s.remove(k)
    }}
    print(f({n}, m, s, {{}}, Set(), ks))
}}

main()
"
                )
            };
            let (_, out) = both(&src(100));
            assert_eq!(out, b"0\n", "{body} with {key}");
            assert_eq!(
                access_calls(&src(100)),
                access_calls(&src(1100)),
                "{body} with {key} calls a helper in the loop"
            );
        }
    }
}

/// The compiled hash is `Vm::scalar_hash` for ints of every size: a key it hashed another way would go to
/// the helper.
#[test]
#[cfg(target_arch = "x86_64")]
fn random_int_keys_are_found_with_no_helper() {
    let mut x = 0x2545_f491_4f6c_dd1du64;
    let keys: Vec<String> = (0..10_000)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            // Bits 0-61 are the largest inline range; the shift gives small keys too.
            let n = (x as i64 >> 2) >> ((x >> 7) % 60);
            n.to_string()
        })
        .collect();
    let keys = keys.join(", ");
    let src = |rounds: usize| {
        format!(
            "\
fn sum(m: Map[int, int], keys: List[int], n: int) -> int {{
    t := 0
    r := 0
    while r < n {{
        i := 0
        while i < 10000 {{
            t += m[keys[i]] - keys[i] % 1000
            i += 1
        }}
        r += 1
    }}
    return t
}}

fn main() {{
    keys := [{keys}]
    m: Map[int, int] = {{}}
    for k in keys {{ m[k] = k % 1000 }}
    print(sum(m, keys, {rounds}))
}}

main()
"
        )
    };
    let (_, out) = both(&src(2));
    assert_eq!(out, b"0\n");
    assert_eq!(access_calls(&src(1)), access_calls(&src(3)));
}

/// Keys at the edges of the compiled search answer as in the interpreter: both ends of the inline range, a
/// boxed int, two ints with one hash, a removed key, an empty map, a key set after a cleanup, and `str`
/// keys beside `int` keys.
#[test]
fn int_key_edge_cases_match_the_interpreter() {
    let src = "\
import Hashable from std.cmp

fn probe[K: Hashable](m: Map[K, int], s: Set[K], k: K) -> str {
    old := m.get(k)
    seen := \"{k in m} {m.contains(k)} {old} {k in s} {s.contains(k)}\"
    if k in m {
        m[k] += 1
        m[k] = m[k] * 2
        return \"{seen} {m[k]}\"
    }
    return seen
}

fn main() {
    big := 4611686018427387904
    two53 := 9007199254740992
    keys := [0, 1, -1, -7, big - 1, big, -big, -big - 1, two53, two53 + 1, two53 + 2, -two53, -two53 - 1]
    m: Map[int, int] = {}
    s: Set[int] = Set()
    for k in keys { print(\"empty {probe(m, s, k)}\") }
    for i in 0..keys.len() {
        m[keys[i]] = i
        s.insert(keys[i])
        for k in keys { print(\"{i} {k}: {probe(m, s, k)}\") }
    }
    for i in 0..keys.len() {
        if i % 2 == 0 {
            _ := m.remove(keys[i])
            s.remove(keys[i])
        }
    }
    for k in keys { print(\"removed {k}: {probe(m, s, k)}\") }
    for i in 0..500 {
        m[i * 3] = i
        s.insert(i * 3)
    }
    for i in 0..490 {
        _ := m.remove(i * 3)
        s.remove(i * 3)
    }
    for i in 0..500 { print(\"cleaned {i * 3}: {probe(m, s, i * 3)}\") }
    for k in keys {
        m[k] = 7
        s.insert(k)
        print(\"again {k}: {probe(m, s, k)}\")
    }
    print(m.len(), s.len(), m)

    words := {\"a\": 1, \"b\": 2}
    for w in [\"a\", \"b\", \"c\"] { print(probe(words, {\"b\"}, w)) }
    mixed: Map[Hashable, int] = {0: 1, \"a\": 2, 5: 3, true: 4, \"5\": 5}
    some: Set[Hashable] = {5, \"a\", false}
    ks: List[Hashable] = [0, 5, \"a\", \"5\", true, false, 1, 6, \"\"]
    for k in ks { print(\"mixed {k}: {probe(mixed, some, k)}\") }
}

main()
";
    let (_, out) = both(src);
    let out = String::from_utf8(out).unwrap();
    for line in [
        "8 9007199254740992: true true 8 true true 18",
        "9 9007199254740993: true true 9 true true 20",
        "8 9007199254740993: false false None false false",
        "removed 0: false false None false false",
        "mixed 5: true true 3 true true 8",
    ] {
        assert!(out.contains(line), "no `{line}` in:\n{out}");
    }
}

/// A read, an overwrite and a membership test of a `str` key that is there call no helper, for the very
/// object that is stored and for another object with the same short text. A `Map[Any, int]` too.
#[test]
#[cfg(target_arch = "x86_64")]
fn a_str_key_lookup_calls_no_helper() {
    for keys in ["stored", "equal"] {
        for body in [
            "t += m[k]",
            "m[k] = i",
            "m[k] += 1",
            "m[k] = (m.get(k) ?? 0) + 1",
            "if k in m { t += 1 }",
            "if m.contains(k) { t += 1 }",
            "if m.get(k) != no { t += 1 }",
            "if k in s { t += 1 }",
            "if s.contains(k) { t += 1 }",
            "t += a[k]",
        ] {
            let src = |n: usize| {
                format!(
                    "\
import Hashable from std.cmp

fn f(n: int, m: Map[str, int], s: Set[str], a: Map[Hashable, int], ks: List[str], no: int?) -> int {{
    t := 0
    i := 0
    while i < n {{
        k := ks[i % 50]
        {body}
        i += 1
    }}
    return t + m.len() + s.len()
}}

fn main() {{
    m: Map[str, int] = {{}}
    s: Set[str] = Set()
    a: Map[Hashable, int] = {{0: 0}}
    stored: List[str] = []
    equal: List[str] = []
    for i in 0..50 {{
        k := \"key é {{i}}\"
        m[k] = i * 3
        s.insert(k)
        a[k] = i
        stored.push(k)
        equal.push(\"key é {{i}}\")
    }}
    # The first search of a key computes its hash.
    for k in equal {{ assert k in s }}
    print(f({n}, m, s, a, {keys}, None))
}}

main()
"
                )
            };
            assert_eq!(
                access_calls(&src(100)),
                access_calls(&src(1100)),
                "{body} with {keys} keys calls a helper in the loop"
            );
        }
    }
}

/// `str` keys at the edges of the compiled search answer as in the interpreter: the empty text, both sides
/// of the inline limit, letters of two and four bytes, NUL bytes at the end, a removed key, a key added
/// again, a table after a cleanup, enough keys that many share a tag, and `str` beside `int` keys.
#[test]
fn str_key_edge_cases_match_the_interpreter() {
    let src = "\
import Hashable from std.cmp

fn probe[K: Hashable](m: Map[K, int], s: Set[K], k: K) -> str {
    old := m.get(k)
    seen := \"{k in m} {m.contains(k)} {old} {k in s} {s.contains(k)}\"
    if k in m {
        m[k] += 1
        m[k] = m[k] * 2
        return \"{seen} {m[k]}\"
    }
    return seen
}

fn keys() -> List[str] {
    out := [\"\", \"a\", \"ab\", \"é\", \"😀\", \"\\0\", \"a\\0\", \"a\\0\\0\"]
    for n in [21, 22, 23, 300] {
        out.push(\"x\".repeat(n))
        out.push(\"x\".repeat(n - 1) + \"y\")
        out.push(\"é\".repeat(n / 2))
    }
    return out
}

fn main() {
    m: Map[str, int] = {}
    s: Set[str] = Set()
    ks := keys()
    for i in 0..ks.len() {
        m[ks[i]] = i
        s.insert(ks[i])
        for j in 0..ks.len() {
            print(\"{i} {j}: {probe(m, s, ks[j])}\")
            print(\"{i} {j} equal: {probe(m, s, keys()[j])}\")
        }
    }
    for i in 0..ks.len() {
        if i % 2 == 0 {
            _ := m.remove(ks[i])
            s.remove(ks[i])
        }
    }
    for k in keys() { print(\"removed {k.len()}: {probe(m, s, k)}\") }
    for i in 0..3000 {
        m[\"n{i}\"] = i
        s.insert(\"n{i}\")
    }
    for i in 0..2990 {
        _ := m.remove(\"n{i}\")
        s.remove(\"n{i}\")
    }
    for i in 0..3000 { print(\"cleaned {i}: {probe(m, s, \"n{i}\")}\") }
    for k in keys() {
        m[k] = 7
        s.insert(k)
        print(\"again {k.len()}: {probe(m, s, k)}\")
    }
    print(m.len(), s.len(), m)

    mixed: Map[Hashable, int] = {1: 1, \"1\": 2, true: 3, 0: 4, \"\": 5}
    some: Set[Hashable] = {\"1\", 2}
    ones: List[Hashable] = [1, \"1\", true, 0, \"\", \"2\", 2, false]
    for k in ones { print(\"mixed {k}: {probe(mixed, some, k)}\") }
}

main()
";
    let (_, out) = both(src);
    let out = String::from_utf8(out).unwrap();
    for line in [
        "0 0 equal: true true 2 true true 6",
        "0 1: false false None false false",
        "removed 0: false false None false false",
        "removed 1: true true",
        "cleaned 2989: false false None false false",
        "cleaned 2999: true true 2999 true true 6000",
        "again 300: true true 7 true true 16",
    ] {
        assert!(out.contains(line), "no `{line}` in:\n{out}");
    }
}

/// A `str` key that is not there raises the interpreter's own error, with its line.
#[test]
fn a_missing_str_key_faults_as_in_the_interpreter() {
    let src = "\
fn f(m: Map[str, int], n: int) -> int {
    t := 0
    for i in 0..n {
        t += m[\"key-{i % 10}\"]
        if i == n - 1 { t += m[\"key-x\"] }
    }
    return t
}

m: Map[str, int] = {}
for i in 0..10 { m[\"key-{i}\"] = i }
print(f(m, 1000))
";
    let (interpreted, _) = run_err(src, false);
    assert!(interpreted.is_some(), "a missing key must fault");
    assert_eq!(run_err(src, true).0, interpreted);
}

/// A map that grows and shrinks inside the loop that reads it: no address of the old table is used.
#[test]
fn a_loop_that_changes_the_map_it_reads_matches() {
    let src = "\
fn f(m: Map[int, int], n: int) -> int {
    t := 0
    i := 0
    while i < n {
        m[i] = i
        t += m[i] + m[i / 2 + i / 4]
        if i % 3 == 0 and i > 8 {
            if m.remove(i - 1) != None { t += 1 }
            m[i - 1] = 5
        }
        if i in m { t += m.get(i) ?? 0 }
        i += 1
    }
    return t
}

m: Map[int, int] = {}
print(f(m, 3000), m.len())
";
    both(src);
}

/// A tuple key of plain values, nested ones too, stays in compiled code: its hash and its compare run no
/// user code.
#[test]
fn a_tuple_key_of_plain_values_stays_compiled() {
    for (row, body, want) in [
        ("k in m", "if k in m { t += 1 }", "750"),
        ("m.contains", "if m.contains(k) { t += 1 }", "750"),
        ("m.get", "if m.get(k) != no { t += 1 }", "750"),
        ("m[k]", "if k in m { t += m[k] }", "1500"),
        ("m[k] = v", "m[k] = i", "0"),
        ("m.insert", "if m.insert(k, i) == no { t += 1 }", "1"),
        ("m.remove", "if m.remove(k) != no { t += 1 }", "3"),
        ("x in s", "if k in s { t += 1 }", "750"),
        ("s.contains", "if s.contains(k) { t += 1 }", "750"),
        ("s.insert", "if s.insert(k) { t += 1 }", "1"),
        ("s.remove", "if s.remove(k) { t += 1 }", "3"),
        ("x in xs", "if k in xs { t += 1 }", "750"),
        (
            "literal",
            "t += {k: 1, (2, (\"z\", true)): 2}.len()",
            "2000",
        ),
    ] {
        let src = format!(
            "\
type Key = (int, (str, bool))

fn op(m: Map[Key, int], s: Set[Key], xs: List[Key], ks: List[Key], n: int, no: int?) -> int {{
    t := 0
    i := 0
    while i < n {{
        k := ks[i % 4]
        {body}
        i += 1
    }}
    return t
}}

a: Key = (1, (\"x\", true))
b: Key = (1, (\"y\", true))
c: Key = (4611686018427387904, (\"\", false))
d: Key = (1, (\"x\", false))
print(op({{a: 1, b: 2, c: 3}}, {{a, b, c}}, [a, b, c], [a, b, c, d], 1000, None))
"
        );
        let (vm, out) = both(&src);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            format!("{want}\n"),
            "{row}"
        );
        let (_, runs, bails, _) = counters(&vm);
        assert!(runs > 0, "{row}: op did not run compiled");
        assert_eq!(bails, 0, "{row}: deopts");
    }
}

/// A tuple that holds a struct at any level runs the struct's own `hash` and `eq`, so it leaves compiled
/// code first and each hook prints once. A very deep tuple answers as in the interpreter.
#[test]
fn a_tuple_key_with_a_hook_inside_runs_it_once() {
    let src = "\
import Eq, Hashable from std.cmp

struct K(Eq, Hashable) {
    n: int

    fn hash(self) -> int {
        print(\"hash {self.n}\")
        return 7
    }

    fn eq(self, other: K) -> bool {
        print(\"eq {self.n} {other.n}\")
        return self.n == other.n
    }
}

type Key = (int, (K, int))

fn op(m: Map[Key, int], s: Set[Key], xs: List[Key], k: Key) -> int {
    t := 0
    if k in m { t += 1 }
    if m.contains(k) { t += 10 }
    if m.get(k) != None { t += 100 }
    t += m[k] * 1000
    m[k] = 5
    if k in s { t += 10000 }
    if s.insert(k) { t += 100000 }
    if k in xs { t += 1000000 }
    if m.remove(k) != None { t += 10000000 }
    return t
}

type Deep = (((((((((((int, int), int), int), int), int), int), int), int), int), int), int)

fn deep(m: Map[Deep, int], k: Deep, other: Deep) -> str {
    return \"{k in m} {m[k]} {other in m} {m.get(other)}\"
}

fn nest(n: int) -> Deep {
    return (((((((((((n, 1), 2), 3), 4), 5), 6), 7), 8), 9), 10), 11)
}

fn main() {
    a: Key = (1, (K(1), 2))
    b: Key = (1, (K(2), 2))
    print(op({a: 1, b: 2}, {a}, [a, b], b))
    print(deep({nest(1): 5}, nest(1), nest(2)))
}

main()
";
    assert!(compiles(src, "op"), "op is not compiled");
    let (_, out) = both(src);
    let out = String::from_utf8(out).unwrap();
    assert!(
        out.ends_with("\n11102111\ntrue 5 false None\n"),
        "{}",
        &out[out.len().saturating_sub(300)..]
    );
}

/// The check of a tuple key looks at 16 values at most, those of inner tuples included, so a tuple that
/// holds one inner tuple many times costs no more than any other.
#[test]
fn a_tuple_key_over_the_size_limit_leaves_compiled_code() {
    let ints = |n: usize| vec!["7"; n].join(", ");
    let shared = "a := (1, 2, 3, 4)\nb := (a, a, a, a)\nk := (b, b, b, b)";
    let nested = (0..9).fold("1".to_string(), |t, n| format!("({t}, {n})"));
    for (row, key, compiled) in [
        ("16 values", format!("k := ({})", ints(16)), true),
        ("17 values", format!("k := ({})", ints(17)), false),
        (
            "8 levels of pairs",
            format!("k := {}", &nested[1..nested.len() - 4]),
            true,
        ),
        ("9 levels of pairs", format!("k := {nested}"), false),
        ("one inner tuple many times", shared.to_string(), false),
    ] {
        let src = format!(
            "\
fn op[K: Hashable](m: Map[K, int], k: K, n: int) -> int {{
    t := 0
    i := 0
    while i < n {{
        if k in m {{ t += 1 }}
        i += 1
    }}
    return t
}}

{key}
print(op({{k: 1}}, k, 1000))
"
        );
        let (vm, out) = both(&src);
        assert_eq!(String::from_utf8(out).unwrap(), "1000\n", "{row}");
        let (_, runs, bails, _) = counters(&vm);
        assert!(runs > 0, "{row}: op did not run compiled");
        assert_eq!(bails == 0, compiled, "{row}: {bails} deopts");
    }
}
