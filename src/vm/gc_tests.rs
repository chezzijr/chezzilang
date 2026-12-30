// Extracted from vm/mod.rs (test module). `super::` == the `vm` module.
use super::*;

/// A value reachable only via the operand stack (mid-expression temporary) must survive a
/// collection — the headline use-after-collect trap. Each list is built, left on the stack,
/// then indexed; a GC fires (stress) between build and index.
#[test]
fn value_only_on_operand_stack_survives() {
    assert_eq!(
        run_capture_stress("print([\"1\", \"2\", \"3\"][0] + [\"4\", \"5\"][1])"),
        "15\n"
    );
}

/// A value held only in a call-frame local slot survives collections triggered by later
/// allocations in the same frame.
#[test]
fn value_in_frame_slot_survives() {
    let src = "\
fn main() {
    x := [\"1\", \"2\"]
    junk := \"3\"
    more := [\"4\", \"5\", \"6\"]
    print(x)
}
main()";
    assert_eq!(run_capture_stress(src), "['1', '2']\n");
}

/// A value reachable only through a module's globals (the namespace cache root) survives.
#[test]
fn value_in_module_global_survives() {
    let src = "\
K := [\"7\", \"8\"]
fn main() {
    a := \"1\"
    b := [\"2\", \"3\"]
    print(K)
}
main()";
    assert_eq!(run_capture_stress(src), "['7', '8']\n");
}

/// A value reachable only through a closure's captured environment survives — after the
/// defining frame is gone, only the closure object holds it.
#[test]
fn value_in_closure_capture_survives() {
    let src = "\
fn make() -> fn() -> str {
    secret := \"42\"
    return fn(): secret
}
fn main() {
    g := make()
    junk := [\"1\", \"2\", \"3\"]
    print(g())
}
main()";
    assert_eq!(run_capture_stress(src), "42\n");
}

/// Set algebra with heap-allocated (string) elements under GC stress: the source set, the
/// argument set, and the freshly-built result must all survive a collection mid-operation.
#[test]
fn set_algebra_survives_gc_stress() {
    let src = "\
a := Set.from_iter([\"al\" + \"pha\", \"be\" + \"ta\", \"gam\" + \"ma\"])
b := Set.from_iter([\"be\" + \"ta\", \"de\" + \"lta\"])
print(a.union(b).len())
print(a.intersection(b).len())
print(a.difference(b).len())
total := 0
for w in a {
    total += w.len()
}
print(total)";
    // alpha+beta+gamma = 5+4+5 = 14
    assert_eq!(run_capture_stress(src), "4\n1\n2\n14\n");
}

/// `list.sort()` over Comparable structs whose `compare` allocates (triggering GC mid-sort) must
/// not collect the in-flight elements OR the source list — even when the receiver is an inline
/// temporary (popped before dispatch, so otherwise unrooted). Regression for the M7-G3 review.
#[test]
fn struct_sort_survives_gc_stress() {
    let src = "\
import Comparable, Eq from std.cmp
struct M(Comparable, Eq) {
    c: int
    fn compare(self, other: M) -> int {
        junk := [\"{self.c}\", \"{other.c}\"]
        return self.c - other.c
    }
    fn eq(self, other: M) -> bool {
        return self.c == other.c
    }
}
fn make() -> List[M] {
    xs := []
    i := 0
    while i < 8 {
        xs.push(M((i * 5) % 7))
        i = i + 1
    }
    return xs
}
fn main() {
    xs := make()
    xs.sort()
    out := \"\"
    for m in xs {
        out = out + \"{m.c}\"
    }
    print(out)
    make().sort()              # inline temporary receiver
    print(\"ok\")
}
main()";
    assert_eq!(run_capture_stress(src), "00123456\nok\n");
}

/// TICKET-146: a tuple ordering walk re-enters a user `compare` that allocates (GC mid-walk). The
/// list being sorted, each tuple, and an inline-temporary operand pair must all stay rooted.
#[test]
fn tuple_ordering_survives_gc_stress() {
    let src = "\
import Comparable, Eq from std.cmp
struct M(Comparable, Eq) {
    c: int
    fn compare(self, other: M) -> int {
        junk := [\"{self.c}\", \"{other.c}\"]
        return self.c - other.c
    }
    fn eq(self, other: M) -> bool {
        return self.c == other.c
    }
}
fn make() -> List[(M, int)] {
    xs := []
    i := 0
    while i < 8 {
        xs.push((M((i * 5) % 7), i))
        i = i + 1
    }
    return xs
}
fn main() {
    xs := make()
    xs.sort()
    out := \"\"
    for t in xs {
        out = out + \"{t.0.c}\"
    }
    print(out)
    make().sort()
    print((M(1), 2) < (M(1), 3))
    print((M(2), 2) < (M(1), 3))
}
main()";
    assert_eq!(run_capture_stress(src), "00123456\ntrue\nfalse\n");
}

/// M23 — `==` dispatching to a user `eq` that ALLOCATES (triggering GC mid-compare). `eq_operator`
/// POPS both operands before `run_proto`, so an inline-temporary operand (`M(1) == M(2)`) is reachable
/// only through the argument vec while the callee runs — the same rooting question
/// `struct_sort_survives_gc_stress` asks of `compare`. Not expressible in `tests/chz/` (no way to force
/// a collection from `assert`), which is why it lives here.
#[test]
fn struct_eq_dispatch_survives_gc_stress() {
    let src = "\
import Eq from std.cmp
struct M(Eq) {
    c: int
    fn eq(self, other: M) -> bool {
        junk := [\"{self.c}\", \"{other.c}\"]
        return junk[0] == junk[1]
    }
}
fn make(n: int) -> M {
    return M(n)
}
fn main() {
    a := make(3)
    out := \"\"
    i := 0
    while i < 8 {
        # both an inline-temporary operand and a rooted local, plus the negated spelling
        if a == make(i % 4) {
            out = out + \"y\"
        } elif make(i) != make(i) {
            out = out + \"!\"
        } else {
            out = out + \"n\"
        }
        i = i + 1
    }
    print(out)
}
main()";
    assert_eq!(run_capture_stress(src), "nnnynnny\n");
}

/// A struct key's `hash()` allocates (triggering GC mid-operation). The map/set obj and the
/// in-flight key/value — popped off the operand stack before dispatch — must stay rooted across
/// every hash, including with an INLINE-TEMPORARY receiver (`make_map().get(k)`). Regression for
/// the hash-table struct-key rooting.
#[test]
fn map_struct_key_survives_gc_stress() {
    let src = "\
import Hashable from std.cmp
struct K(Hashable) {
    n: int
    fn hash(self) -> int {
        junk := [\"{self.n}\", \"{self.n + 1}\"]
        return self.n
    }
}
fn make_map() -> Map[K, str] {
    m: Map[K, str] = {}
    i := 0
    while i < 8 {
        m[K(i)] = \"{i}\"
        i = i + 1
    }
    return m
}
fn main() {
    m := make_map()
    out := \"\"
    for k in m.keys() {
        out = out + m[k]
    }
    print(out)
    print(m.contains(K(3)))
    print(m.get(K(5)))
    print(make_map().get(K(2)))   # inline-temporary receiver
    print(m.remove(K(0)))
    print(m.len())
}
main()";
    assert_eq!(run_capture_stress(src), "01234567\ntrue\n5\n2\n0\n7\n");
}

/// Set construction (`Set([..])`) + `add` over structs whose `hash()` allocates, including
/// algebra — none of the elements may be collected mid-hash.
#[test]
fn set_struct_hash_survives_gc_stress() {
    let src = "\
import Hashable from std.cmp
struct K(Hashable) {
    n: int
    fn hash(self) -> int {
        junk := [\"{self.n}\"]
        return self.n
    }
}
fn main() {
    a := Set.from_iter([K(1), K(2), K(2), K(3)])
    print(a.len())
    a.insert(K(3))
    a.insert(K(4))
    print(a.len())
    b := Set.from_iter([K(3), K(4), K(5)])
    print(a.union(b).len())
    print(a.intersection(b).len())
    print(a.difference(b).len())
}
main()";
    // a = {1,2,3,4}; b = {3,4,5}; |a∪b|=5, |a∩b|=2, |a\\b|=2
    assert_eq!(run_capture_stress(src), "3\n4\n5\n2\n2\n");
}

/// M23 Task 4 — the CONTAINER twin of [`set_struct_hash_survives_gc_stress`]: every probe now
/// dispatches a user `eq`, so a probe re-enters the VM (and can collect) where before it was pure
/// `&self`. The receiver, the needle, the wire of a half-built local `SetData`/`MapData`/`Vec` and a
/// freshly-snapshotted key are all off the operand stack at that moment. `hash` is deliberately
/// allocation-FREE here so the only re-entry under test is `eq`'s. Inline-temporary receivers
/// (`make_set().contains(..)`) are the sharpest case: nothing but the rooting keeps them alive.
#[test]
fn set_struct_eq_survives_gc_stress() {
    let src = "\
import Eq, Hashable from std.cmp
struct K(Eq, Hashable) {
    n: int
    fn hash(self) -> int {
        return self.n % 3
    }
    fn eq(self, other: K) -> bool {
        junk := [\"{self.n}\", \"{other.n}\"]
        return junk[0] == junk[1]
    }
}
fn make_set() -> Set[K] {
    return Set.from_iter([K(1), K(2), K(2), K(3)])
}
fn make_list() -> List[K] {
    return [K(1), K(2), K(2), K(3)]
}
fn make_map() -> Map[K, str] {
    m: Map[K, str] = {}
    i := 0
    while i < 6 {
        m[K(i)] = \"{i}\"
        i = i + 1
    }
    return m
}
fn main() {
    a := make_set()
    print(a.len())
    a.insert(K(3))
    a.insert(K(4))
    print(a.len())
    b := Set.from_iter([K(3), K(4), K(5)])
    print(a.union(b).len(), a.intersection(b).len(), a.difference(b).len())
    print((a | b).len(), (a ^ b).len())
    print(make_set().contains(K(2)))              # inline-temporary receiver
    print(K(3) in make_set())
    print(make_list().index_of(K(3)), make_list().unique().len())
    print(K(2) in make_list())
    m := make_map()
    print(m.contains(K(4)), m.get(K(5)), make_map().get(K(2)), m[K(1)])
    print(m.merge(make_map()).len(), m.remove(K(0)), m.len())
    m.update(make_map())
    print(m.len())
    print({K(7): \"7\", K(7): \"8\"}.len(), {K(9), K(9)}.len())   # map/set literals
    print(Map.from_iter([(K(1), \"1\"), (K(1), \"2\")]).len())              # Map() ctor
    print(Set.from_iter(make_list()).len())                                   # Set() ctor
}
main()";
    // a = {1,2,3,4}; b = {3,4,5}; |a∪b|=5, |a∩b|=2, |a\\b|=2, |a^b|=3
    assert_eq!(
        run_capture_stress(src),
        "3\n4\n5 2 2\n5 3\ntrue\ntrue\n3 3\ntrue\ntrue 5 2 1\n6 0 5\n6\n1 1\n1\n3\n"
    );
}

/// M23 Task 4 — the `RwShared` read-view probes (`contains`/`has`/`get_key`) reconstruct the stored
/// element/key FROM THE WIRE before comparing it, so that reconstruction is a fresh object reachable
/// only from a Rust local while a now-re-entrant `eq` runs. `Atomic.cas` is deliberately absent: it
/// compares under `core.v.lock()` and stays on the structural path (see `netio.rs`).
#[test]
fn rwshared_struct_eq_survives_gc_stress() {
    let src = "\
import RwShared from std.concurrency
import ConcurrentList, ConcurrentMap, ConcurrentSet from std.concurrency.collection
import Eq, Hashable from std.cmp
struct K(Eq, Hashable) {
    n: int
    fn hash(self) -> int {
        return self.n % 3
    }
    fn eq(self, other: K) -> bool {
        junk := [\"{self.n}\", \"{other.n}\"]
        return junk[0] == junk[1]
    }
}
fn main() {
    # LIST values, not str: a freshly-rebuilt list can never alias an interned program constant,
    # so an unrooted `v` really is collectable while `eq` runs.
    m: Map[K, List[str]] = {K(1): [\"1\"], K(2): [\"2\", \"3\"]}
    box := ConcurrentMap(RwShared(m))
    print(box.contains(K(1)), box.contains(K(9)), box.get(K(2)), box.get(K(9)))
    s := ConcurrentSet(RwShared(Set.from_iter([K(1), K(2)])))
    print(s.contains(K(2)), s.contains(K(7)))
}
main()";
    assert_eq!(
        super::golden_tests::vm_run_file_stress(src, crate::native::HostConfig::default()),
        "true false ['2', '3'] None\ntrue false\n"
    );
}

/// M23 adversarial review, HIGH — a container-equality arm SNAPSHOTS the child handles into a Rust
/// local and then walks it. The M23 rooting design rooted the two source CONTAINERS, which does not
/// keep those children alive: an `eq` that empties the sources orphans every element still to be
/// compared, and the next `heap.get` on one is `dangling GcRef` (an uncatchable abort) — or, before
/// the collection catches up, a compare against a recycled object. The defence measured the same
/// `xs == ys` answering `true` at 0 allocations, `false` at 2000 and aborting at 40000: equality
/// whose ANSWER depends on GC timing. Under `run_capture_stress` (collect at every allocation) the
/// pre-fix binary aborts on the first arm below; the fix roots the snapshot itself
/// (`Vm::with_elem_roots`), inductively down the recursion.
///
/// Every arm the review named is exercised: list, tuple, set, map (keys AND values), struct fields,
/// enum payloads, plus `seq_slot`'s callers (`in` / `contains` / `index_of` / `unique`) and the
/// set-algebra worker.
#[test]
fn container_eq_snapshot_survives_an_eq_that_empties_the_sources() {
    let src = "\
import Eq, Hashable from std.cmp
xs: List[K] = []
ys: List[K] = []
armed: List[int] = []

struct K(Eq, Hashable) {
    n: int
    fn hash(self) -> int {
        return 0
    }
    fn eq(self, other: K) -> bool {
        # ONE mutation per armed walk: EMPTY the two source lists in place, so the only remaining
        # reference to the elements the caller already snapshotted is that Rust-local snapshot —
        # then allocate, so the stress collector actually runs while the walk still holds them.
        if armed.len() > 0 {
            armed.remove(0)
            while xs.len() > 0 {
                xs.remove(0)
            }
            while ys.len() > 0 {
                ys.remove(0)
            }
            junk := [\"{self.n}\", \"{other.n}\"]
        }
        return self.n == other.n
    }
}

fn reset() {
    while armed.len() > 0 {
        armed.remove(0)
    }
    while xs.len() > 0 {
        xs.remove(0)
    }
    while ys.len() > 0 {
        ys.remove(0)
    }
    xs.push(K(1))
    xs.push(K(2))
    ys.push(K(1))
    ys.push(K(2))
}

fn arm() {
    armed.push(1)
}

fn main() {
    # The List arm: the compare of element 0 empties both sources; element 1 is compared from the
    # snapshot alone. Pre-fix this is `dangling GcRef` (abort) under stress.
    reset()
    arm()
    print(xs == ys)
    # A nested list — the recursion must root at EVERY level, not just the top.
    reset()
    arm()
    print([xs] == [ys])
    # `seq_slot`'s callers: `in`, `contains`, `index_of` (the needle is a FRESH K, so the identity
    # short-circuit cannot hide the dispatch).
    reset()
    arm()
    print(K(2) in xs)
    reset()
    arm()
    print(xs.contains(K(2)))
    reset()
    arm()
    print(xs.index_of(K(2)))
    # `unique` walks its own accumulator as well as the receiver snapshot.
    reset()
    arm()
    print(xs.unique().len())
    # Set algebra: `mine`/`other`/`out` are three Rust locals over the same orphaned elements.
    reset()
    sa := Set.from_iter(xs)
    sb := Set.from_iter(ys)
    reset()
    arm()
    print(sa.union(sb).len())
}
main()";
    assert_eq!(run_capture_stress(src), "true\ntrue\ntrue\ntrue\n1\n2\n2\n");
}

/// The Map and Set container arms of the same defect: a heap Map/Set is the one container a user
/// `eq` can empty IN PLACE while its entries are being walked out of a Rust-local snapshot.
#[test]
fn map_and_set_eq_snapshot_survives_an_eq_that_empties_the_sources() {
    let src = "\
import Eq, Hashable from std.cmp
sa: Set[K] = Set.from_iter([])
sb: Set[K] = Set.from_iter([])
ma: Map[K, List[str]] = {}
mb: Map[K, List[str]] = {}
armed: List[int] = []

struct K(Eq, Hashable) {
    n: int
    fn hash(self) -> int {
        return self.n
    }
    fn eq(self, other: K) -> bool {
        if armed.len() > 0 {
            armed.remove(0)
            sa.remove(K(1))
            sa.remove(K(2))
            sb.remove(K(1))
            sb.remove(K(2))
            ma.remove(K(1))
            ma.remove(K(2))
            mb.remove(K(1))
            mb.remove(K(2))
            junk := [\"{self.n}\", \"{other.n}\"]
        }
        return self.n == other.n
    }
}

fn reset() {
    while armed.len() > 0 {
        armed.remove(0)
    }
    sa.insert(K(1))
    sa.insert(K(2))
    sb.insert(K(1))
    sb.insert(K(2))
    # LIST values, not str: a rebuilt list can never alias an interned program constant.
    ma[K(1)] = [\"1\"]
    ma[K(2)] = [\"2\"]
    mb[K(1)] = [\"1\"]
    mb[K(2)] = [\"2\"]
}

fn main() {
    reset()
    armed.push(1)
    print(sa == sb)
    reset()
    armed.push(1)
    print(ma == mb)
}
main()";
    assert_eq!(run_capture_stress(src), "true\ntrue\n");
}

/// W25 P0 — the bulk Map/Set METHODS root the two source CONTAINERS, not the children of their
/// Rust-local entry snapshots. A user `eq` that empties the real operands mid-walk (as it can: a
/// heap Set/Map is mutated in place) orphans every entry still to be compared, and the next
/// `elem_equal` reads a freed slot (`dangling GcRef`). The `==` walk and the set OPERATORS already
/// root their snapshot elements (`Vm::with_elem_roots`, `set_op`); these five arms did not.
///
/// Each arm runs against 8 identical keys, so the first duplicate reaches `elem_equal`; `eq` then
/// clicks `armed`, empties both real operands, and allocates, and the loop continues over the
/// snapshot. Under capture-at-every-allocation the pre-fix binary aborts.
#[test]
fn bulk_map_set_methods_root_their_snapshot_elements() {
    let src = "\
import Eq, Hashable from std.cmp
sa: Set[K] = Set.from_iter([])
sb: Set[K] = Set.from_iter([])
ma: Map[K, List[str]] = {}
mb: Map[K, List[str]] = {}
armed: List[int] = []

struct K(Eq, Hashable) {
    n: int
    fn hash(self) -> int {
        return self.n
    }
    fn eq(self, other: K) -> bool {
        if armed.len() > 0 {
            armed.remove(0)
            # Empty the REAL operands, not a copy: the method already snapshotted their entries into
            # a Rust local, so the elements still to be compared are reachable only from that local.
            while sa.len() > 0 {
                sa.remove(K(sa.len() - 1))
            }
            while sb.len() > 0 {
                sb.remove(K(sb.len() - 1))
            }
            while ma.len() > 0 {
                ma.remove(K(ma.len() - 1))
            }
            while mb.len() > 0 {
                mb.remove(K(mb.len() - 1))
            }
            junk := [\"{self.n}\", \"{other.n}\"]
        }
        return self.n == other.n
    }
}

fn fill() {
    while armed.len() > 0 {
        armed.remove(0)
    }
    i := 0
    while i < 8 {
        sa.insert(K(i))
        sb.insert(K(i))
        ma[K(i)] = [\"v{i}\"]
        mb[K(i)] = [\"v{i}\"]
        i = i + 1
    }
}

fn main() {
    fill()
    armed.push(1)
    print(sa.union(sb).len())
    fill()
    armed.push(1)
    print(sa.intersection(sb).len())
    fill()
    armed.push(1)
    print(sa.difference(sb).len())
    fill()
    armed.push(1)
    print(ma.merge(mb).len())
    fill()
    armed.push(1)
    print(ma.update(mb))
}
main()";
    assert_eq!(run_capture_stress(src), "8\n8\n0\n8\n()\n");
}

/// Same hazard via `sort_by` with an allocating comparator on an inline-temporary list.
#[test]
fn struct_sort_by_inline_temporary_survives_gc_stress() {
    let src = "\
import Comparable, Eq from std.cmp
struct M(Comparable, Eq) {
    c: int
    fn compare(self, other: M) -> int {
        junk := [\"{self.c}\"]
        return self.c - other.c
    }
    fn eq(self, other: M) -> bool {
        return self.c == other.c
    }
}
fn make() -> List[M] {
    xs := []
    i := 0
    while i < 6 {
        xs.push(M((i * 5) % 7))
        i = i + 1
    }
    return xs
}
fn main() {
    make().sort_by(fn(a: M, b: M) -> int: a.compare(b))
    print(\"ok\")
}
main()";
    assert_eq!(run_capture_stress(src), "ok\n");
}

/// An `Err` value propagated by `?` through a function boundary survives collection.
#[test]
fn value_propagated_by_try_survives() {
    let src = "\
fn d() -> str! {
    return !\"99\"
}
fn use() -> str! {
    x := d()?
    return ?x
}
fn main() {
    match use() {
        ?v: print(v)
        !e: print(\"got {e}\")
    }
}
main()";
    assert_eq!(run_capture_stress(src), "got 99\n");
}

/// An allocation-heavy loop's garbage must be reclaimed: the live set stays bounded rather
/// than growing with the iteration count (threshold-driven GC, not stress mode).
#[test]
fn allocation_loop_is_bounded() {
    let src = "\
fn main() {
    i := 0
    while i < 10000 {
        x := [\"{i}\"]
        i += 1
    }
    print(i)
}
main()";
    let (out, live) = run_with(src, false);
    assert_eq!(out.unwrap(), "10000\n");
    // Without collection this would be ~20000+ live objects; the threshold GC keeps it small.
    assert!(
        live < 2000,
        "heap not bounded: {live} live objects after 10000 allocating iterations"
    );
}

/// Stress-mode collection must not change observable behavior on a feature-rich program.
#[test]
fn hello_chz_identical_under_gc_stress() {
    let expected = include_str!("../../examples/hello.expected");
    assert_eq!(
        run_capture_stress(include_str!("../../examples/hello.chz")),
        expected
    );
}

/// Stress vs. normal must agree on a program exercising structs, enums, closures, and match.
#[test]
fn stress_matches_normal_on_mixed_program() {
    let src = "\
struct Box {
    v: int
    fn get(self) -> int {
        return self.v
    }
}
enum Opt {
    Has(int)
    Nope
}
fn pick(o: Opt) -> int {
    match o {
        Opt.Has(n) { return n }
        Opt.Nope { return -1 }
    }
}
fn main() {
    b := Box(7)
    add := fn(x: int) -> int: x + b.get()
    print(add(3))
    print(pick(Opt.Has(9)))
    print(pick(Opt.Nope))
    items := [\"1\", \"2\", \"3\"]
    for s in items {
        print(s)
    }
}
main()";
    let normal = run_capture(src).unwrap();
    assert_eq!(run_capture_stress(src), normal);
}

/// Concurrency C4 rooting: a `spawn`'s args, a pending task's captured closure env,
/// and the values queued in a `Channel` / boxed in a `Shared` must all survive collections that
/// fire (under stress) between registration and the nursery's join. Each task allocates strings
/// so a missing root would corrupt the output (or panic on a dangling `GcRef`).
#[test]
fn spawn_pending_tasks_survive_gc_stress() {
    let src = "\
fn work(tag: str, out: Channel[str]) {
    out.send(\"{tag}!\")
}
fn main() {
    ch := Channel[str]()
    base := \"100\"
    parallel {
        spawn work(\"1\", ch)
        spawn work(\"2\", ch)
        spawn {
            ch.send(\"blk-{base}\")
        }
    }
    print(ch.len())
    for _ in 0..3 {
        print(ch.recv())
    }
}
main()";
    // Measured (20/20 identical on the M:N engine): `ch.len()` is deterministic (`parallel`
    // joins all three spawns before the block continues), but which of the two racing `work`
    // sends and the block `spawn` lands first in `recv` order is a genuine race — compare
    // order-insensitively against the real measured line set, same shape as
    // `executor_tasks_survive_gc_stress`.
    let expected = "3\n1!\n2!\nblk-100\n";
    let normal = run_capture(src).unwrap();
    assert_same_lines(&normal, expected);
    assert_same_lines(&run_capture_stress(src), expected);
}

/// B3.1 regression: a core nested *inside* another core. The channel core is reachable ONLY
/// through the `Shared` box's value once `stash`'s local channel handle is gone — its queued
/// `"hello"` (a heap `Str` handle embedded in the channel core's queue) must still be traced
/// as a GC root, or `gc_stress` sweeps it and `recv` dangles. Pins that `collect_gcrefs` recurses
/// into nested cores.
#[test]
fn nested_core_contents_survive_gc_stress() {
    let src = "import Shared from std.concurrency\n\
fn stash(s: Shared[Channel[str]]) {
    ch := s.get()
    ch.send(\"hello\")
}
fn main() {
    s := Shared(Channel[str]())
    stash(s)
    base := \"100\"
    ch := s.get()
    print(ch.recv())
}
main()";
    let normal = run_capture(src).unwrap();
    assert_eq!(normal, "hello\n");
    assert_eq!(
        run_capture_stress(src),
        normal,
        "nested core contents must survive GC"
    );
}

/// `Shared` box + `update`'s re-entrant call survive GC stress (the box is re-rooted across the
/// nested user-fn call; the boxed list's elements stay reachable through collections).
#[test]
fn shared_box_survives_gc_stress() {
    let src = "import Shared from std.concurrency\n\
fn appended(xs: List[str], v: str) -> List[str] {
    xs.push(v)
    return xs
}
fn push_one(s: Shared[List[str]], v: str) {
    s.update(fn(xs): appended(xs, v))
}
fn main() {
    s := Shared([\"0\"])
    parallel {
        spawn push_one(s, \"1\")
        spawn push_one(s, \"2\")
    }
    print(s.get())
}
main()";
    // The two spawns race for `s`'s lock, so which of "1"/"2" lands first is NOT guaranteed — measured: 300 stress-mode runs under
    // `RUST_TEST_THREADS=4` contention produced BOTH `['0','1','2']` and `['0','2','1']`, so an
    // order-exact comparison here is a real (if rare) flake, not a guaranteed invariant. What IS
    // guaranteed, and what this test is actually for, is that every pushed element survives GC — so
    // compare as a sorted multiset, order-independent.
    let out = run_capture_stress(src);
    let mut got: Vec<&str> = out
        .trim()
        .trim_matches(|c| c == '[' || c == ']')
        .split(", ")
        .collect();
    got.sort_unstable();
    assert_eq!(
        got,
        vec!["'0'", "'1'", "'2'"],
        "all three pushes must survive GC (order not guaranteed)"
    );
}

/// Executor: a submitted task closure must survive GC firing between the `submit` and the job's
/// completion, and across each task's re-entrant call. Under eager `submit` the job already holds the
/// closure by handle when `submit` returns, so this covers the job's root as well as the heap root. Each task allocates a string into a Channel — a missing root would corrupt
/// the output or dangle a `GcRef`.
/// The std pool under GC stress: a job captures the pool handle itself (a struct of channels and
/// boxes, sent by handle), so the closure and the pool must survive every collection and the job
/// must run. Watchdogged: a root bug here could hang the whole test binary.
#[test]
fn eager_executor_self_capturing_closure_survives_gc_stress_parallel() {
    let src = "import Executor from std.concurrency.executor\n\
fn main() {
    ch := Channel[str]()
    ex := Executor.new(1)
    ex.submit(fn(_): ch.send(\"saw {ex}\"))
    ex.shutdown()
    print(ch.recv())
}
main()";
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(run_capture_stress(src));
    });
    let got = rx
        .recv_timeout(std::time::Duration::from_secs(60))
        .expect("submit must not hold the executor lock across the worker rebuild (deadlock)");
    // The handle renders as its struct repr; the point is that it crossed and the job ran.
    assert!(got.starts_with("saw Executor("), "got: {got:?}");
}

#[test]
fn executor_tasks_survive_gc_stress() {
    let src = "import Executor from std.concurrency.executor\n\
fn work(tag: str, out: Channel[str]) {
    out.send(\"{tag}!\")
}
fn main() {
    ch := Channel[str]()
    ex := Executor.new(1)
    ex.submit(fn(_): work(\"1\", ch))
    ex.submit(fn(_): work(\"2\", ch))
    ex.shutdown()
    for _ in 0..2 {
        print(ch.recv())
    }
}
main()";
    // Two Executor jobs race to send on a shared channel, so which one lands first is a genuine
    // M:N race (not a rooting bug) — compare order-insensitively.
    let normal = run_capture(src).unwrap();
    assert_same_lines(&run_capture_stress(src), &normal);
}

/// `snapshot_value` itself is pure alloc (no GC), but each insert path interleaves snapshots with
/// the ELEMENTS' re-entrant `hash()` (which allocates junk here → GC can fire). A snapshot made for
/// one element must be rooted (stack slot for NewMap/NewSet + map/set index-set; operand stack for
/// Map()/Set() ctors) before the NEXT element's `hash()` runs, else it is collected and reads/algebra
/// go wrong. Mutate the originals after insert to prove the collection holds SNAPSHOTS, not aliases.
#[test]
fn map_struct_key_snapshot_survives_gc_stress() {
    let src = "\
import Hashable from std.cmp
struct K(Hashable) {
    n: int
    fn hash(self) -> int {
        junk := [\"{self.n}\", \"{self.n + 1}\"]
        return self.n
    }
}
fn main() {
    a := K(1)
    b := K(2)
    m: Map[K, str] = {a: \"1\", b: \"2\"}   # NewMap literal
    s := {a, b, K(3)}                          # NewSet literal
    a.n = 90                                   # mutate originals AFTER insert
    b.n = 91
    mi := Map.from_iter([(K(4), \"4\"), (K(5), \"5\")])  # Map.from_iter(iterable)
    si := Set.from_iter([K(6), K(7), K(6)])                # Set.from_iter(iterable)
    c := K(8)
    s.insert(c)
    c.n = 92
    ks := \"\"
    for k in m.keys() {
        ks = ks + \"{k.n}\"
    }
    print(ks)                                  # 12 (snapshots, not 90/91)
    print(s.difference({K(1), K(2), K(3), K(8)}).len())   # 0 (all present as snapshots)
    print(mi.keys()[0].n)                      # 4
    print(si.len())                            # 2
}
main()";
    assert_eq!(run_capture_stress(src), "12\n0\n4\n2\n");
}

/// A boxed float (one outside the inline range) held ONLY inside a list must be traced
/// by `children()`/`gc_roots` (via `Value::child_gcref`, which must match the boxed-float tag as well
/// as the Obj tag) or it is swept while live — a silent use-after-free surfacing only under GC pressure.
/// Build a list of floats, stress-collect between allocations, then read them back.
#[test]
fn boxed_float_in_list_survives_collect() {
    let src = "\
fn main() {
    xs := [1e300, 2e300, 4e300, 1.5]
    junk := [\"1\", \"2\", \"3\", \"4\"]
    more := [\"5\", \"6\"]
    print(xs[0] + xs[1] + xs[2], xs[3])
}
main()";
    assert_eq!(run_capture_stress(src), "7e+300 1.5\n");
}

/// A boxed big-int (`Obj::BigInt`, > 2^62) held only inside a list survives GC stress too.
#[test]
fn boxed_bigint_in_list_survives_collect() {
    let src = "\
fn main() {
    xs := [4611686018427387905, 4611686018427387906]
    junk := [\"1\", \"2\", \"3\"]
    print(xs[0])
    print(xs[1])
}
main()";
    assert_eq!(
        run_capture_stress(src),
        "4611686018427387905\n4611686018427387906\n"
    );
}

/// Regression: RwShared[Set]/[Map] `contains`/`has`/`get_key` on a TEMPORARY receiver whose
/// element/key is a struct with a user `hash`. `hash_value` dispatches that hash (re-enters the VM,
/// allocates → GC under stress); the receiver handle `h` was popped off the operand stack at
/// dispatch (`recv = self.pop()`), so unless it is rooted across the hash the collector frees it and
/// the following `rwshared_core(h)` hits a freed slot (use-after-free / `unreachable!()` panic).
/// Fixed by hashing via `hash_key_rooted(k, &[Value::obj(h), k], span)` (mirrors arith.rs:913/921).
/// Chained calls (`make_*().probe(...)`) keep the RwShared reachable ONLY through the popped `recv`.
#[test]
fn rwshared_probe_struct_key_rooted_across_hash() {
    let src = "\
import Hashable from std.cmp
import RwShared from std.concurrency
import ConcurrentMap, ConcurrentSet from std.concurrency.collection
struct P(Hashable) {
    x: int
    fn hash(self) -> int {
        pad := [self.x, self.x + 1]   # allocate inside hash → GC mid-probe under stress
        return pad[0] * 31
    }
}

fn make_set() -> ConcurrentSet[P] {
    return ConcurrentSet(RwShared(Set.from_iter([P(1), P(2), P(3)])))
}

fn make_map() -> ConcurrentMap[P, int] {
    return ConcurrentMap(RwShared({P(1): 10, P(2): 20}))
}

fn main() {
    print(make_set().contains(P(2)))
    print(make_map().contains(P(1)))
    match make_map().get(P(2)) {
        ?v: print(v)
        None: print(\"none\")
    }
}
main()";
    assert_eq!(
        super::golden_tests::vm_run_file_stress(src, crate::native::HostConfig::default()),
        "true\ntrue\n20\n"
    );
}

/// W6-7 — the GC now SHORT-CIRCUITS a core whose cached summary says its payload holds no
/// `Handle` and no nested core. That memo is only sound if EVERY store refreshes it, and the
/// `Shared`/`RwShared`/`Atomic` payload is *replaced* (`set`/`update`/`write`/`store`/`exchange`/
/// `cas`/`add`), not mutated in place. Under GC stress a stale `CLEAN` would free a value that is
/// live only through the core. Handle-bearing payloads (closures) and nested cores are the arms
/// that must stay DIRTY.
#[test]
fn gc_stress_values_parked_in_cores() {
    let src = "\
import Atomic, RwShared, Shared from std.concurrency
import Executor from std.concurrency.executor

struct Bag {
    xs: List[str]
}

fn main() {
    # REPLACING stores on every single-value core, interleaved with allocation.
    s := Shared(Bag([\"1\"]))
    for i in 0..20 {
        s.update(fn(b): Bag(b.xs + [\"{i}\"]))
        junk := [\"{i}\", \"{i + 1}\"]
    }
    print(s.get().xs.len())

    rw := RwShared([\"0\"])
    for i in 0..20 {
        rw.write(fn(xs): xs + [\"{i}\"])
        junk := [\"{i}\"]
    }
    print(rw.get().len())

    a := Atomic([\"9\"])
    for i in 0..10 {
        a.store([\"{i}\", \"{i}\"])
        junk := [\"{i}\"]
    }
    print(a.load()[0])

    # A payload that DOES root the heap: a closure with captures, parked in a channel.
    ch := Channel[fn() -> str]()
    tag := \"42\"
    ch.send(fn() -> str: tag)
    filler := []
    for i in 0..30 {
        filler.push([\"{i}\"])
    }
    f := ch.recv() else: panic(\"ch closed\")
    print(f())

    # A NESTED core inside a core: the outer must stay DIRTY so the inner's contents stay rooted.
    inner := Channel[str]()
    inner.send(\"7\")
    outer := Shared(inner)
    for i in 0..30 {
        junk := [\"{i}\"]
    }
    got := outer.get().recv() else: panic(\"inner closed\")
    print(got)

    # An Executor queue holding submitted closures across a stressed run.
    ex := Executor.new(1)
    note := \"5\"
    ex.submit(fn(_): print(note))
    for i in 0..20 {
        junk := [\"{i}\"]
    }
    ex.shutdown()
}
main()";
    assert_eq!(run_capture_stress(src), "21\n21\n9\n42\n7\n5\n");
}

/// `min`/`max`/`min_by`/`max_by` now return `Some(<extremum>)`, so the winning element travels one
/// hop further than it used to. When a re-entrant `compare`/key extractor has REMOVED that element
/// from the live receiver, the GC-rooted snapshot is the ONLY thing keeping it alive across the
/// re-entry's collections, and the returned `Some` then carries an element the source no longer
/// contains. **Verified to discriminate**: swapping either helper's `push(<snapshot>)` for a
/// non-rooting push turns this into *dangling GcRef (object was collected while still reachable)*.
/// (The `Some` allocation itself cannot collect — `Heap::alloc` never GCs; the only collection
/// boundary THIS PATH can reach is `run_until`'s instruction boundary (the other collection site,
/// `Vm::sample_mem_cap`, runs once per task start — before a method call runs, not during it, so
/// it is unreachable from here), which is why the wrap-before-unroot order in
/// `list_reduce_extreme`/`list_min_max_by` is belt-and-braces rather than load-bearing.)
#[test]
fn min_max_some_payload_survives_gc() {
    // `compare` shrinks the module-global receiver, so by the time the scan finishes the winner
    // (`P(str(1), 1)`) is reachable ONLY through the rooted snapshot.
    let min_src = "\
import Comparable, Eq from std.cmp
struct P(Comparable, Eq) {
    tag: str
    k: int
    fn compare(self, other: P) -> int {
        pts.remove(0)
        return self.k - other.k
    }
    fn eq(self, other: P) -> bool {
        return self.k == other.k
    }
}
pts: List[P] = [P(\"3\", 3), P(\"1\", 1), P(\"2\", 2)]
fn main() {
    match pts.min() {
        ?p: print(p.tag)
        None: print(\"none\")
    }
}
main()";
    assert_eq!(run_capture_stress(min_src), "1\n");
    // …and the `min_by` path, whose key extractor does the shrinking.
    let by_src = "\
struct Q {
    tag: str
    k: int
}
qs: List[Q] = [Q(\"3\", 3), Q(\"1\", 1), Q(\"2\", 2)]
fn key(q: Q) -> int {
    qs.remove(0)
    return q.k
}
fn main() {
    match qs.min_by(key) {
        ?q: print(q.tag)
        None: print(\"none\")
    }
}
main()";
    assert_eq!(run_capture_stress(by_src), "1\n");
}

/// TICKET-246 — a `Shared` state lives in the run's one heap, rooted at `stack[0]` of the box
/// context. Under gc-stress a collection runs at every instruction INSIDE the closure, with the
/// caller's context parked: the state, the closure, its captures and the slot-door values must all
/// survive, and the caller's own values must be intact after the call. The state is built
/// across three updates, then read back three ways.
#[test]
fn shared_state_survives_collections_inside_its_closure() {
    let src = "\
import Shared from std.concurrency
struct Acc {
    log: List[str]
    n: int
}
fn tag(i: int) -> str {
    return \"t\" + \"{i}\"
}
fn add(a: Acc, s: str) -> Acc {
    junk := [\"1\", \"2\", \"3\"]
    a.log.push(s + \"{junk.len()}\")
    a.n += 1
    return a
}
fn main() {
    keep := [\"7\", \"8\"]
    s := Shared(Acc([\"0\"], 0))
    for i in 0..3 {
        pre := \"p\" + \"{i}\"
        s.update(fn(a): add(a, pre + tag(i)))
    }
    print(s.read(fn(a): a.log.len() + a.n))
    print(s.get().log)
    print(s)
    s.set(Acc([\"9\"], 9))
    print(s.read(fn(a): a.log[0] + \"{a.n}\"))
    print(keep)
}
main()";
    assert_eq!(
        run_capture_stress(src),
        "7\n['0', 'p0t03', 'p1t13', 'p2t23']\n\
         Shared(Acc(log=['0', 'p0t03', 'p1t13', 'p2t23'], n=3))\n99\n['7', '8']\n"
    );
}

/// TICKET-246 — the `RwShared` twin under gc-stress: a value built across three `write`s, then
/// every read (`get`, `read`, display, the collection views and writers) taken while the heap
/// collects at each safepoint. M3.3: a read returns the box's value by handle; a value is rooted
/// only by the box and by what the reader does next, so a missing root here is a freed slot read
/// back as a wrong value.
#[test]
fn rwshared_state_and_reader_copies_survive_collections() {
    let src = "\
import Hashable from std.cmp
import RwShared from std.concurrency
import Eq, Hashable from std.cmp
# The std-internal primitives are called directly: this harness compiles one module.
struct Acc(Hashable) {
    log: List[str]
    n: int
}
struct K(Eq, Hashable) {
    id: str
    fn hash(self) -> int {
        junk := [\"1\", \"2\"]
        return self.id.len() + junk.len()
    }
    fn eq(self, other: K) -> bool {
        junk := [\"3\"]
        return self.id == other.id and junk.len() == 1
    }
}
fn add(a: Acc, s: str) -> Acc {
    junk := [\"1\", \"2\", \"3\"]
    a.log.push(s + \"{junk.len()}\")
    a.n += 1
    return a
}
fn main() {
    keep := [\"7\", \"8\"]
    w := RwShared(Acc([\"0\"], 0))
    for i in 0..3 {
        pre := \"p\" + \"{i}\"
        w.write(fn(a): add(a, pre))
    }
    print(w.read(fn(a): a.log.len() + a.n))
    print(w.get().log)
    print(w)
    m: RwShared[Map[K, List[str]]] = RwShared({})
    xs: RwShared[List[List[str]]] = RwShared([])
    st: RwShared[Set[K]] = RwShared(Set[K]())
    for i in 0..4 {
        m._set_key(K(\"k\" + \"{i}\"), [\"{i}\", \"{i + 1}\"])
        xs._push([\"{i}\"])
        st._add(K(\"k\" + \"{i % 2}\"))
    }
    print(m._get_key(K(\"k2\")), m._has(K(\"k9\")), m._len())
    print(m._get_or_insert(K(\"k1\"), [\"0\"]), m._get_or_insert(K(\"k7\"), [\"7\"]))
    _ := m._remove_key(K(\"k0\"))
    print(xs._at(1), xs._slice(1..3), xs._len())
    print(st._contains(K(\"k1\")), st._len(), m._len())
    st._remove(K(\"k1\"))
    print(st.get().len())
    print(keep)
}
main()";
    assert_eq!(
        run_capture_stress(src),
        "7\n['0', 'p03', 'p13', 'p23']\n\
         RwShared(Acc(log=['0', 'p03', 'p13', 'p23'], n=3))\n\
         ['2', '3'] false 4\n['1', '2'] ['7']\n\
         ['1'] [['1'], ['2']] 4\ntrue 2 4\n1\n['7', '8']\n"
    );
}

/// TICKET-246 — a box closure reads one heap-allocated `str` global twice with nothing else holding
/// it and allocations in between. M3.3: the closure runs in the caller's context, so the global is
/// rooted by the run's module table; a missing root would sweep it and re-hand its slot.
#[test]
fn box_slot_door_cache_is_rooted_across_collections() {
    let src = "\
import Shared from std.concurrency
KS: str = \"abcdefghijklmnopqrstuvwxyz0123456789abcdefghijklmnopqrstuvwxyz\"
fn probe(x: int) -> int {
    n := KS.len()
    junk := [\"{x}\", \"{x + 1}\", \"{x + 2}\"]
    more := [\"{n}\", \"{n + 1}\"]
    m := KS.len()
    return n + m + junk.len() + more.len()
}
fn main() {
    s := Shared(0)
    s.update(probe)
    print(s.get())
    print(s.read(probe))
}
main()";
    assert_eq!(run_capture_stress(src), "129\n129\n");
}

/// TICKET-246 — two boxes deep under gc-stress: the inner closure reads an aggregate module
/// global (the view is seated through the caller chain while every heap but the innermost is
/// parked) and allocates; both states and the root's values survive.
#[test]
fn nested_shared_calls_survive_collections_at_every_depth() {
    let src = "\
import Shared from std.concurrency
G: List[str] = [\"1\", \"2\"]
fn main() {
    a: Shared[List[str]] = Shared([\"0\"])
    b: Shared[List[str]] = Shared([])
    fn inner(ys: List[str]) -> List[str] {
        ys.push(G[1] + \"{G.len()}\")
        return ys
    }
    fn outer(xs: List[str]) -> List[str] {
        b.update(inner)
        xs.push(\"{b.read(fn(ys): ys.len())}\" + G[0])
        return xs
    }
    a.update(outer)
    a.update(outer)
    print(a.get())
    print(b.get())
    print(G)
}
main()";
    assert_eq!(
        run_capture_stress(src),
        "['0', '11', '21']\n['22', '22']\n['1', '2']\n"
    );
}

/// M2.2 — run `src` (a push loop past a container's capacity, then a print of it) and check:
/// the grows retired the old blocks on the run's retire lists, a collection frees them all, and
/// the container reads back intact (the print, and the same program under gc-stress).
fn growth_retires_until_collect(src: &str, want: &str) {
    growth_retires_index_until_collect(src, want, 0);
}

/// [`growth_retires_until_collect`], and at least `min_index` of the retired blocks are old
/// index tables of a map or a set.
fn growth_retires_index_until_collect(src: &str, want: &str, min_index: usize) {
    use super::rvec::{test_counts, test_serial, test_track};
    let _g = test_serial();
    let owned = src.to_string();
    let (out, retired, index, left, freed) = std::thread::Builder::new()
        .stack_size(VM_STACK_BYTES)
        .spawn(move || {
            test_track();
            let mut vm = Vm::new(Arc::new(test_program(&owned).expect("compiles")));
            // The counts below are what the run's grows left retired: an env
            // `CHEZZI_GC_STRESS` collect inside the run would free them first. The stressed run
            // is the `run_capture_stress` check at the end.
            vm.gc_stress = false;
            let result = vm.run();
            vm.finish_run(result).expect("runs");
            // A worker shell adopts its own retire list into the run's core only when the shell
            // drops, and `run_root` detaches its helper threads (a demoted one may still block), so
            // that drop can trail the end of `run`. On an idle box it has happened; under the full
            // suite's load the read raced it ("got 0" for 3 retirements). Wait for the adoption
            // rather than race it; a run that truly retired nothing still fails after the timeout.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            let (mut own, mut core) = vm.heap.retired_len();
            let mut index = vm.heap.retired_index_blocks();
            while (own + core < 3 || index < min_index) && std::time::Instant::now() < deadline {
                std::thread::yield_now();
                (own, core) = vm.heap.retired_len();
                index = vm.heap.retired_index_blocks();
            }
            let before = test_counts().1;
            vm.gc_collect();
            let freed = test_counts().1 - before;
            let (own2, core2) = vm.heap.retired_len();
            (captured(vm.out), own + core, index, own2 + core2, freed)
        })
        .expect("failed to spawn VM thread")
        .join()
        .expect("VM thread panicked");
    assert_eq!(out, want);
    assert!(
        retired >= 3,
        "each grow retired its old block, got {retired}"
    );
    assert!(
        retired - index >= 1,
        "a grow retired an old entry block, got {retired} blocks, {index} index blocks"
    );
    assert!(
        index >= min_index,
        "an index grow retired the old table, got {index} < {min_index} index blocks"
    );
    assert_eq!(left, 0, "the collection freed every retired block");
    assert!(
        freed >= retired,
        "the collection freed {freed} < {retired} blocks"
    );
    assert_eq!(run_capture_stress(src), want);
}

#[test]
fn list_growth_retires_until_collect() {
    let src = "\
fn main() {
    xs: List[int] = [0]
    for i in 1..100 {
        xs.push(i)
    }
    print(xs.len(), xs[0], xs[50], xs[99])
}
main()";
    growth_retires_until_collect(src, "100 0 50 99\n");
}

#[test]
fn bytearray_growth_retires_until_collect() {
    let src = "\
fn main() {
    b := bytearray.from_iter(b\"a\")
    for i in 1..100 {
        b.push(i)
    }
    print(b.len(), b[0], b[50], b[99])
}
main()";
    growth_retires_until_collect(src, "100 97 50 99\n");
}

/// M2.3 — a map insert loop past the capacity retires the old entry blocks AND the old index
/// tables; a collection frees them, and the map reads back intact.
#[test]
fn map_insert_growth_retires_index_and_entries() {
    let src = "\
fn main() {
    m: Map[int, int] = {0: 0}
    for i in 1..100 {
        m[i] = i * 2
    }
    print(m.len(), m[0], m[50], m[99])
}
main()";
    growth_retires_index_until_collect(src, "100 0 100 198\n", 3);
}

/// A loop that runs after 100k objects died: a sweep skips the empty slots they left. Walking them all
/// at each of the loop's collections was 204 million slots.
#[test]
fn a_loop_after_a_big_list_died_walks_few_slots() {
    let src = "\
fn keep() -> int {
    xs := [\"item number {i} is longer\" for i in 0..100000]
    return xs.len()
}

fn main() {
    n := keep()
    for i in 0..100000 {
        s := \"item number {i} is longer\"
        n += s.len()
    }
    print(n)
}
main()";
    let (out, walked) = run_capture_counting(src, &GC_WALKED_SLOTS);
    assert_eq!(out.expect("runs"), "2788890\n");
    assert!(
        (100_000..5_000_000).contains(&walked),
        "the sweeps walked {walked} slots for 200k strings"
    );
}

/// A loop that makes one object per step beside a big live list scans that list a few times, not once
/// per 256 objects (about 780 times here).
#[test]
fn a_loop_beside_a_big_list_collects_a_few_times() {
    let src = "\
struct P { a: int }

fn main() {
    ys := [i for i in 0..200000]
    n := 0
    for y in ys {
        p := P(y)
        n += p.a
    }
    print(n)
}
main()";
    let (out, stops) = std::thread::Builder::new()
        .stack_size(VM_STACK_BYTES)
        .spawn(move || {
            let mut vm = Vm::new(Arc::new(test_program(src).expect("compiles")));
            vm.gc_stress = false;
            let result = vm.run_one_worker();
            vm.finish_run(result).expect("runs");
            (captured(vm.out), vm.gc_coord.stop_stats().0)
        })
        .expect("failed to spawn VM thread")
        .join()
        .expect("VM thread panicked");
    assert_eq!(out, "19999900000\n");
    assert!(
        (1..=20).contains(&stops),
        "{stops} collections for 200k small objects"
    );
}

/// M2.9 — a grow loop on one map that allocates no other object retires about 5 MB of entry
/// blocks and index tables and charges about 10 MB in all, under the 16 MiB byte goal of an
/// empty heap. The retired bytes alone start collections (their goal is the live bytes of the
/// last sweep, at least 1 MiB), and those collections free retired blocks during the run.
#[test]
fn map_grow_loop_collects_on_retired_bytes() {
    use super::rvec::{test_counts, test_serial, test_track};
    let _g = test_serial();
    let src = "\
fn main() {
    m: Map[int, int] = {}
    i := 0
    while i < 100000 {
        m[i] = i
        i += 1
    }
    print(m.len())
}
main()";
    let (out, stops, freed) = std::thread::Builder::new()
        .stack_size(VM_STACK_BYTES)
        .spawn(move || {
            test_track();
            let mut vm = Vm::new(Arc::new(test_program(src).expect("compiles")));
            vm.gc_stress = false;
            let before = test_counts().1;
            // One worker: the counts are this thread's, and `main` runs on it.
            let result = vm.run_one_worker();
            let freed = test_counts().1 - before;
            vm.finish_run(result).expect("runs");
            (captured(vm.out), vm.gc_coord.stop_stats().0, freed)
        })
        .expect("failed to spawn VM thread")
        .join()
        .expect("VM thread panicked");
    assert_eq!(out, "100000\n");
    assert!(stops >= 1, "the retired bytes started no collection");
    assert!(freed >= 1, "no retired block was freed during the run");
}

/// M2.3 — the Set twin of [`map_insert_growth_retires_index_and_entries`].
#[test]
fn set_insert_growth_retires_index_and_entries() {
    let src = "\
fn main() {
    s: Set[int] = Set.from_iter([0])
    for i in 1..100 {
        s.insert(i)
    }
    print(s.len(), 0 in s, 50 in s, 99 in s, 100 in s)
}
main()";
    growth_retires_index_until_collect(src, "100 true true true false\n", 3);
}

/// M2.3 — keys whose `hash()` is one constant probe one cluster of the index table; inserts past
/// the table's capacity retire the old index block, and every key reads back.
#[test]
fn constant_hash_growth_retires_old_index() {
    let src = "\
import Eq, Hashable from std.cmp
struct K(Eq, Hashable) {
    n: int
    fn hash(self) -> int {
        return 7
    }
    fn eq(self, other: K) -> bool {
        return self.n == other.n
    }
}

fn main() {
    s: Set[K] = Set.from_iter([K(0)])
    for i in 1..20 {
        s.insert(K(i))
    }
    print(s.len(), K(0) in s, K(19) in s, K(20) in s)
}
main()";
    growth_retires_index_until_collect(src, "20 true true false\n", 3);
}

/// M2.3 — a heap probe walks its candidates once per restart: inserting and finding `N` keys
/// whose `hash()` is one constant reads O(N^2) index slots in all, not O(N^3). The user `eq` makes
/// every compare re-entrant, so this is the rooted, re-validating probe path.
#[test]
fn constant_hash_probe_reads_each_candidate_once() {
    const N: usize = 300;
    let src = format!(
        "\
import Eq, Hashable from std.cmp
struct K(Eq, Hashable) {{
    n: int
    fn hash(self) -> int {{
        return 7
    }}
    fn eq(self, other: K) -> bool {{
        return self.n == other.n
    }}
}}

fn main() {{
    s: Set[K] = Set.from_iter([K(0)])
    for i in 1..{N} {{
        s.insert(K(i))
    }}
    found := 0
    for i in 0..{N} {{
        if K(i) in s {{
            found += 1
        }}
    }}
    print(s.len(), found)
}}
main()"
    );
    let (out, reads) = std::thread::Builder::new()
        .stack_size(VM_STACK_BYTES)
        .spawn(move || {
            let before = super::map_data::slot_reads();
            let mut vm = Vm::new(Arc::new(test_program(&src).expect("compiles")));
            assert!(vm.eq_may_reenter(), "the user eq is the hook");
            let result = vm.run();
            vm.finish_run(result).expect("runs");
            (captured(vm.out), super::map_data::slot_reads() - before)
        })
        .expect("failed to spawn VM thread")
        .join()
        .expect("VM thread panicked");
    assert_eq!(out, format!("{N} {N}\n"));
    // Each of the 2N probes walks the one N-slot cluster about once: at most 2 N^2 reads. A
    // re-walk per compare step costs about N^3 / 3 (9.1M at N = 300).
    assert!(
        reads <= 2 * N * N,
        "{reads} slot reads for {N} keys, over {}",
        2 * N * N
    );
}

/// M2.4 — a struct of more than 3 fields keeps them in a `Spill` RVec of exactly their count. A
/// field write is a slot store: the block stays, nothing retires, and after a collection every
/// field reads back intact (in the heap and in a program under gc-stress).
#[test]
fn spill_field_write_is_slot_store() {
    let _g = super::rvec::test_serial();
    let mut heap = Heap::new();
    let kept = heap.alloc(Obj::Str("kept".into()));
    let h = heap.alloc(Obj::Struct {
        tid: crate::base::op::TID_NONE,
        fields: Fields::from_vec((1..=5).map(Value::int).collect()),
    });
    for i in 0..5 {
        let Obj::Struct { fields, .. } = heap.write(h).get(h) else {
            unreachable!("a struct")
        };
        let v = if i == 2 {
            Value::obj(kept)
        } else {
            Value::int(i as i64 * 10)
        };
        assert!(fields.set(i, v), "field {i} is in range");
    }
    let Obj::Struct {
        fields: Fields::Spill(s),
        ..
    } = heap.get(h)
    else {
        panic!("5 fields spill")
    };
    assert_eq!(s.capacity(), 5, "the spill block holds exactly the fields");
    assert_eq!(heap.retired_len(), (0, 0), "a field write retires nothing");
    heap.mark(h);
    for c in heap.children(h) {
        heap.mark(c);
    }
    heap.sweep();
    let Obj::Struct { fields, .. } = heap.get(h) else {
        unreachable!("a struct")
    };
    let got: Vec<Value> = fields.iter().collect();
    assert_eq!(
        got,
        [
            Value::int(0),
            Value::int(10),
            Value::obj(kept),
            Value::int(30),
            Value::int(40)
        ]
    );
    assert!(matches!(heap.get(kept), Obj::Str(s) if &**s == "kept"));
    let src = "\
struct P {
    a: int
    b: str
    c: int
    d: List[int]
    e: int
}

fn main() {
    p := P(a=1, b=\"x\", c=3, d=[4], e=5)
    p.a = 10
    p.b = \"20\"
    p.d = [\"40\".len()]
    p.e = 50
    junk := [\"1\", \"2\"]
    print(p.a, p.b, p.c, p.d, p.e, junk.len())
}
main()";
    assert_eq!(run_capture_stress(src), "10 20 3 [2] 50 2\n");
}

/// The block of an M2.4 fixed buffer: an `RVec` (so the test does not compile on a `Vec`), and
/// its capacity.
fn rvec_cap(v: &RVec<Value>) -> usize {
    v.capacity()
}

/// M2.4 — a closure's captures live in an exact-length `RVec`: `GetCaptured` reads a slot, and the
/// captures survive collections (gc-stress).
#[test]
fn closure_captures_are_a_fixed_rvec() {
    let mut heap = Heap::new();
    let home = heap.alloc(Obj::Str("home".into()));
    let h = heap.alloc(Obj::Closure {
        proto: 0,
        captured: vec![Value::int(1), Value::int(2)].into(),
        home,
    });
    let Obj::Closure { captured, .. } = heap.get(h) else {
        unreachable!("a closure")
    };
    assert_eq!(rvec_cap(captured), 2);
    let src = "\
fn mk(a: str, b: int) -> fn() -> str {
    return fn() -> str: a + \"{b}\"
}

fn main() {
    f := mk(\"7\", 8)
    junk := [\"1\", \"2\"]
    print(f(), f(), junk.len())
}
main()";
    assert_eq!(run_capture_stress(src), "78 78 2\n");
}

/// An enum payload of up to 3 values lives inside the object and needs no second block. A longer one is
/// in one exact-length block.
#[test]
fn a_small_enum_payload_needs_no_second_block() {
    use super::rvec::{test_counts, test_serial};
    let _g = test_serial();
    let mut vm = Vm::new(Arc::new(crate::vm::tests::empty_program()));
    let (a0, _) = test_counts();
    vm.alloc_enum("Option", "None", &[]);
    vm.alloc_enum("Option", "Some", &[Value::int(1)]);
    Fields::from_slice(&[Value::int(1); 3]);
    assert_eq!(test_counts().0, a0, "a small payload allocates no block");
    let Fields::Spill(block) = Fields::from_slice(&[Value::int(1); 4]) else {
        unreachable!("four values spill")
    };
    assert_eq!((test_counts().0, rvec_cap(&block)), (a0 + 1, 4));
    let src = "\
enum Shape {
    Dot
    Circle(str, int)
}

fn main() {
    xs := [Shape.Dot, Shape.Circle(\"3\", 4), Shape.Dot]
    junk := [\"1\", \"2\"]
    n := 0
    for x in xs {
        match x {
            Shape.Dot {
                n += 1
            }
            Shape.Circle(s, r) {
                print(s, r)
            }
        }
    }
    print(n, junk.len())
}
main()";
    assert_eq!(run_capture_stress(src), "3 4\n2 2\n");
}

/// A value that holds no data is one object per run: 10,000 of each shape, all held in lists, need no
/// more objects than 10 of each.
#[test]
fn values_with_no_data_share_one_object() {
    let live_after = |n: usize| {
        let src = format!(
            "\
struct Marker {{}}

enum Color {{
    Red
    Green
}}

fn save(i: int) -> ! {{
    if i < 0 {{ return !\"negative\" }}
    return ?()
}}

nones: List[int?] = []
oks: List[!] = []
colors: List[Color] = []
markers: List[Marker] = []

fn main() {{
    for i in 0..{n} {{
        nones.push(None)
        oks.push(save(i))
        colors.push(Color.Red)
        markers.push(Marker())
    }}
    print(nones.len(), oks.len(), colors.len(), markers.len())
}}
main()"
        );
        let (out, live) = run_with(&src, false);
        assert_eq!(out.unwrap(), format!("{n} {n} {n} {n}\n"));
        live
    };
    let (few, many) = (live_after(10), live_after(10_000));
    assert!(
        many <= few,
        "{many} objects for 10,000 rounds, {few} for 10"
    );
}

/// The run's shared objects are GC roots: each shape is made, dropped and made again with a collection
/// at every step. An error with no data, which is not shared, lives as long as its line.
#[test]
fn shared_empty_values_survive_gc_stress() {
    let src = "\
struct Marker {}

struct Gone(Error) {
    fn error(self) -> str {
        return \"gone\"
    }
}

enum Color {
    Red
    Green
}

fn save() -> ! {
    return ?()
}

fn fail() -> int!Gone {
    return !Gone()
}

fn main() {
    for _ in 0..3 {
        n: int? = None
        print(n, save(), Color.Red, Marker(), Gone())
        junk := [\"1\", \"2\"]
        match fail() {
            ?_ { print(\"no error\") }
            !e { print(e, e.origin() != None, junk.len()) }
        }
    }
}
main()";
    let round = "None () Red Marker() Gone()\n";
    let out = run_capture_stress(src);
    assert_eq!(out, format!("{round}Gone() true 2\n").repeat(3));
}

/// Two handles on one heap make the same shared object.
#[test]
fn two_handles_share_one_empty_object() {
    use crate::base::op::{TID_NONE, VID_NONE_VARIANT, VID_OK, VID_SOME};
    let marker = |tid| Obj::Struct {
        tid,
        fields: Fields::from_slice(&[]),
    };
    let variant = |variant_id, payload: &[Value]| Obj::Enum {
        variant_id,
        payload: Fields::from_slice(payload),
    };
    let program = crate::vm::tests::empty_program();
    let mut a = Heap::new();
    // SAFETY: one thread uses both handles, and neither sweeps.
    let mut b = unsafe { a.attach() };
    let made = [&mut a, &mut b].map(|h| {
        [
            h.alloc_shared(marker(0), &program),
            h.alloc_shared(marker(1), &program),
            h.alloc_shared(variant(VID_NONE_VARIANT, &[]), &program),
            h.alloc_shared(variant(VID_OK, &[Value::nil()]), &program),
            h.alloc_shared(variant(VID_SOME, &[Value::nil()]), &program),
        ]
    });
    assert_eq!(made[0], made[1]);
    let mut distinct = made[0].to_vec();
    distinct.dedup();
    assert_eq!((distinct.len(), a.empty_roots().len()), (5, 5));

    // A value with data, and a type with no id, get an object each.
    assert_ne!(
        a.alloc_shared(variant(VID_SOME, &[Value::int(1)]), &program),
        a.alloc_shared(variant(VID_SOME, &[Value::int(1)]), &program)
    );
    assert_ne!(
        a.alloc_shared(marker(TID_NONE), &program),
        a.alloc_shared(marker(TID_NONE), &program)
    );
}

/// An empty error is not shared, whether its `error` is its own or a protocol's default: `!x` stamps the
/// object. Neither is the copy that a map keeps of it.
#[test]
fn an_empty_error_gets_an_object_each() {
    let live_after = |n: usize| {
        let src = format!(
            "\
import Hashable from std.cmp

protocol Named {{
    fn error(self) -> str {{
        return \"named\"
    }}
}}

struct Gone(Error) {{
    fn error(self) -> str {{
        return \"gone\"
    }}
}}

struct Inherits(Named) {{}}

enum Miss(Error) {{
    NotFound
    fn error(self) -> str {{
        return \"miss\"
    }}
}}

struct Key(Error, Hashable) {{
    fn error(self) -> str {{
        return \"key\"
    }}
}}

a: List[Gone] = []
b: List[Inherits] = []
c: List[Miss] = []
d: List[Map[Key, int]] = []

fn main() {{
    for i in 0..{n} {{
        a.push(Gone())
        b.push(Inherits())
        c.push(Miss.NotFound)
        d.push({{Key(): i}})
    }}
}}
main()"
        );
        let (out, live) = run_with(&src, false);
        assert_eq!(out.unwrap(), "");
        live
    };
    // Per round: three errors, a map, and the map's copy of its key.
    let grown = live_after(110) - live_after(10);
    assert!(grown >= 500, "{grown} more objects for 100 more rounds");
}

/// M2.4 — a module's global slots live in an `RVec`: a global write is a slot store (no block
/// retires), and the globals survive collections (gc-stress).
#[test]
fn module_slots_are_an_rvec() {
    let _g = super::rvec::test_serial();
    let src = "\
K := [\"7\"]
N := 0
fn main() {
    for i in 0..20 {
        N = N + i
    }
    junk := [\"1\", \"2\"]
    print(K, N, junk.len())
}
main()";
    let owned = src.to_string();
    let (out, caps, retired) = std::thread::Builder::new()
        .stack_size(VM_STACK_BYTES)
        .spawn(move || {
            let mut vm = Vm::new(Arc::new(test_program(&owned).expect("compiles")));
            let result = vm.run();
            vm.finish_run(result).expect("runs");
            // The entry module (the one that binds `K`): its block holds exactly its slots.
            let caps = vm
                .module_objs
                .iter()
                .find_map(|m| match vm.heap.get(m) {
                    Obj::Module(md) if md.names().index.contains_key("K") => {
                        let names = md.names();
                        let mut names: Vec<&str> = names.index.keys().map(|k| &**k).collect();
                        names.sort();
                        Some((rvec_cap(&md.slots), md.slots.len(), names.join(",")))
                    }
                    _ => None,
                })
                .expect("the entry module");
            let (own, core) = vm.heap.retired_len();
            (captured(vm.out), caps, own + core)
        })
        .expect("failed to spawn VM thread")
        .join()
        .expect("VM thread panicked");
    assert_eq!(out, "['7'] 190 2\n");
    assert_eq!(
        caps,
        (3, 3, "K,N,main".to_string()),
        "the entry module's block holds exactly its 3 slots"
    );
    assert_eq!(retired, 0, "a global write retires nothing");
    assert_eq!(run_capture_stress(src), "['7'] 190 2\n");
}

/// M2.4 — a parked generator sits behind one atomic owner pointer. The first take owns it; a
/// second take, before the put-back, sees it running and faults; after the put-back a take
/// succeeds again.
#[test]
fn generator_ctx_take_is_exclusive() {
    let mut vm = Vm::new(Arc::new(crate::vm::tests::empty_program()));
    let home = vm.heap.alloc(Obj::Str("home".into()));
    let g = vm.alloc_generator(0, home, None, vec![Value::int(1)]);
    let h = g.as_obj().expect("a generator object");
    let span = Span::RUNTIME;
    let first = vm
        .gen_take(h, span)
        .expect("the first take owns the parked context");
    let second = vm
        .gen_take(h, span)
        .err()
        .expect("a second take sees it running");
    assert!(
        second.message.contains("generator already running"),
        "{}",
        second.message
    );
    vm.gen_put(h, first);
    let third = vm
        .gen_take(h, span)
        .expect("a take after the put-back succeeds");
    assert!(matches!(third.state, GenState::Pending(ref a) if a.len() == 1));
    vm.gen_put(h, third);
}

/// Share the module globals `names` of `src` by handle between `n` worker `Vm`s on one heap. A
/// root `Vm` runs `src`, then waits detached with its roots published; each worker
/// (`spawn_worker`) runs on its own `VM_STACK_BYTES` thread: it attaches, roots the handles on its
/// stack, waits at one barrier with the others, runs `body(i, worker, handles)` and leaves. After
/// the join the root, attached again, returns `check(root, handles, results)`, the results in
/// worker order.
fn share_handle<T: Send + 'static, R: Send + 'static>(
    src: String,
    names: &'static [&'static str],
    n: usize,
    body: impl Fn(usize, &mut Vm, &[GcRef]) -> T + Send + Sync + 'static,
    check: impl FnOnce(&mut Vm, &[GcRef], Vec<T>) -> R + Send + 'static,
) -> R {
    std::thread::Builder::new()
        .stack_size(VM_STACK_BYTES)
        .spawn(move || {
            let mut root = Vm::new(Arc::new(test_program(&src).expect("compiles")));
            let result = root.run();
            root.finish_run(result).expect("runs");
            let handles: Arc<[GcRef]> = names
                .iter()
                .map(|name| {
                    root.module_objs
                        .iter()
                        .find_map(|m| match root.heap.get(m) {
                            Obj::Module(md) => {
                                let slot = md.names().index.get(*name).copied();
                                slot.map(|i| md.slots.get(i as usize))
                            }
                            _ => None,
                        })
                        .and_then(|v| v.as_obj())
                        .unwrap_or_else(|| panic!("the module global {name}"))
                })
                .collect();
            root.gc_attach();
            let go = Arc::new(std::sync::Barrier::new(n));
            let body = Arc::new(body);
            let workers: Vec<Vm> = (0..n).map(|_| root.spawn_worker()).collect();
            // The root waits on the join in the blocking door, so its roots (the module that
            // holds the globals) stay published while the workers collect.
            let results = root.wait_door(&[], |_| {
                let threads: Vec<_> = workers
                    .into_iter()
                    .enumerate()
                    .map(|(i, mut w)| {
                        let (go, body, handles) =
                            (Arc::clone(&go), Arc::clone(&body), Arc::clone(&handles));
                        std::thread::Builder::new()
                            .stack_size(VM_STACK_BYTES)
                            .spawn(move || {
                                w.gc_attach();
                                w.stack.extend(handles.iter().map(|&h| Value::obj(h)));
                                go.wait();
                                let out = body(i, &mut w, &handles);
                                w.gc_leave();
                                out
                            })
                            .expect("spawn a worker")
                    })
                    .collect();
                threads
                    .into_iter()
                    .map(|t| t.join().expect("a worker panicked"))
                    .collect()
            });
            check(&mut root, &handles, results)
        })
        .expect("failed to spawn VM thread")
        .join()
        .expect("VM thread panicked")
}

/// `g.next()` from a test thread, on the frame path: [`Vm::gen_resume`] pushes the body frame
/// (`GenThen::Push`) and this `Vm`'s dispatch loop runs it to its next `yield` (→ `Some(v)`) or its
/// end (→ `None`); no host frame is under it. A Rust panic in the resume ends the task, as a
/// worker's `run_one_fiber` ends it: the holds the resume pushed drop, and each puts its
/// still-running generator back `Done`.
fn generator_next(vm: &mut Vm, h: GcRef, span: Span) -> Result<Value, RuntimeError> {
    let level = vm.frames.len();
    let len = vm.stack.len();
    let holds = vm.held_gens.len();
    let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        vm.gen_resume(h, GenThen::Push, span)?;
        vm.run_until(level)
    }));
    match run {
        Ok(Ok(())) => Ok(vm.pop()),
        Ok(Err(e)) => {
            vm.stack.truncate(len);
            Err(e)
        }
        Err(p) => {
            vm.held_gens.truncate(holds);
            std::panic::resume_unwind(p)
        }
    }
}

/// M2.4 — two threads drive one generator through two `Vm` handles on one heap. Each `.next()`
/// gives a value, `None`, or the "generator already running" fault; no call crashes, every value
/// goes to exactly one caller, in order, and `None` comes only after the last value (a resume
/// that raced a running generator never reads it as exhausted). Run under `CHEZZI_GC_STRESS=1`
/// too.
#[test]
fn generator_next_from_two_tasks_faults_cleanly() {
    const N: i64 = 300;
    let src = format!(
        "\
fn count(n: int) -> Iterator[int] {{
    for i in 0..n {{
        s := [\"{{i}}\"]
        yield i + s.len() - 1
    }}
}}

G := count({N})

fn main() {{}}
main()"
    );
    let clock = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (got, faults, last_val, first_none) = share_handle(
        src,
        &["G"],
        2,
        move |_, w, h| {
            let g = h[0];
            let (mut vals, mut faults, mut none) = (Vec::new(), 0usize, None);
            let tick = || clock.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            for _ in 0..10_000_000 {
                // The loop's back edge: a safepoint, as a bytecode loop has.
                w.gc_poll();
                match generator_next(w, g, Span::RUNTIME) {
                    Ok(r) => match w.heap.get(r.as_obj().expect("an Option")) {
                        Obj::Enum {
                            variant_id,
                            payload,
                        } if *variant_id == crate::base::op::VID_SOME => {
                            vals.push((tick(), payload.get(0).expect("one value").as_int()))
                        }
                        _ => {
                            none = Some(tick());
                            break;
                        }
                    },
                    Err(e) => {
                        assert!(
                            e.message.contains("generator already running"),
                            "{}",
                            e.message
                        );
                        faults += 1;
                        std::thread::yield_now();
                    }
                }
            }
            (vals, faults, none)
        },
        |_, _, drivers| {
            let (mut got, mut faults, mut last_val, mut first_none) =
                (Vec::new(), 0, 0, usize::MAX);
            for (vals, f, none) in drivers {
                assert!(vals.is_sorted(), "one caller sees the values in order");
                last_val = vals
                    .iter()
                    .map(|&(t, _)| t)
                    .max()
                    .unwrap_or(0)
                    .max(last_val);
                first_none = first_none.min(none.expect("each caller ends on None"));
                got.extend(vals.into_iter().map(|(_, v)| v));
                faults += f;
            }
            got.sort();
            (got, faults, last_val, first_none)
        },
    );
    assert_eq!(
        got,
        (0..N).collect::<Vec<_>>(),
        "each value goes to one caller ({faults} faults)"
    );
    assert!(
        first_none > last_val,
        "a None at tick {first_none} came before the last value at tick {last_val}"
    );
}

/// M2.4 fix 1 — a Rust panic inside a resume puts the generator back `Done` (Python marks a
/// generator that raised as finished), so a later resume reads it exhausted, not running.
#[test]
fn a_panic_inside_a_resume_leaves_the_generator_done() {
    let mut vm = Vm::new(Arc::new(crate::vm::tests::empty_program()));
    let home = vm.heap.alloc(Obj::Str("home".into()));
    // No proto 9999 exists, so building the first frame panics inside the resume.
    let g = vm.alloc_generator(9999, home, None, Vec::new());
    let h = g.as_obj().expect("a generator object");
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = generator_next(&mut vm, h, Span::RUNTIME);
    }));
    assert!(r.is_err(), "the resume panicked");
    let Ok(parked) = vm.gen_take(h, Span::RUNTIME) else {
        panic!("the panic put the box back")
    };
    assert!(matches!(parked.state, GenState::Done));
    // The resume's slot hold went with the panic: a stale armed hold would be popped by the next
    // generator's yield in its place.
    assert!(vm.held_gens.is_empty(), "the panic left a slot hold behind");
}

/// M2.5 — two threads race on one list `L` and one map `M` through two `Vm` handles on one heap,
/// by the paths a Chezzi program takes (`core_method`, `get_index`, `drain_iterable`). Thread A
/// pushes, inserts, removes every 7th op, sorts every 500th (`replace`) and keeps a map `Q` as a
/// queue (one key in, the oldest out: a cleanup retires its entry block and index every few ops);
/// thread B reads `L[i]`, `L.len()`, probes `M` and `Q` and iterates them. A racy
/// wrong value or a fault is the user's bug (Go parity); a read of freed memory is not: every read
/// gives a value of its element type, and after a collection `L` and `M` are sane. Run under
/// `CHEZZI_GC_STRESS=1` too.
#[test]
fn two_vms_race_on_one_list_and_map_without_uaf() {
    const OPS: i64 = 10_000;
    const READS: u32 = 16;
    const QUEUE: i64 = 20;
    let src = "\
L: List[int] = []
M: Map[int, str] = {}
Q: Map[int, str] = {}

fn main() {}
main()"
        .to_string();
    // One op of one thread: `Ok(true)` when every value it read has its element type.
    fn writer_op(w: &mut Vm, [l, m, q]: [GcRef; 3], k: i64) -> Result<bool, RuntimeError> {
        let sp = Span::RUNTIME;
        w.core_method(l, "push", &[Value::int(k)], sp)?;
        let s = w.alloc_str(k.to_string());
        w.core_method(m, "insert", &[Value::int(k), s], sp)?;
        if k > 0 && k % 7 == 0 {
            w.core_method(m, "remove", &[Value::int(k - 3)], sp)?;
        }
        let s = w.alloc_str(k.to_string());
        w.core_method(q, "insert", &[Value::int(k), s], sp)?;
        if k >= QUEUE {
            w.core_method(q, "remove", &[Value::int(k - QUEUE)], sp)?;
        }
        if k > 0 && k % 500 == 0 {
            w.core_method(l, "sort", &[], sp)?;
        }
        Ok(true)
    }
    fn is_str(w: &Vm, v: Value) -> bool {
        matches!(v.as_obj().map(|h| w.heap.get(h)), Some(Obj::Str(_)))
    }
    /// `seen` counts the reads that found data: an in-range `L[i]` and a `Some` probe hit.
    fn reader_op(
        w: &mut Vm,
        [l, m, q]: [GcRef; 3],
        k: i64,
        r: u64,
        seen: &mut (usize, usize),
    ) -> Result<bool, RuntimeError> {
        let sp = Span::RUNTIME;
        let mut sane = true;
        // A burst of reads per op, so a read overlaps the writer's grow under stress too (each
        // op starts with a stop there).
        for j in 0..READS {
            let x = r.rotate_left(j * 7) ^ u64::from(j);
            let len = w.core_method(l, "len", &[], sp)?.as_int();
            if len > 0 {
                w.push(Value::obj(l));
                w.push(Value::int((x % len as u64) as i64));
                w.get_index(false, sp)?;
                let v = w.pop();
                let good = v.as_int_inline().is_some_and(|x| (0..OPS).contains(&x));
                seen.0 += usize::from(good);
                sane &= good;
            }
            // `Q` holds the last `QUEUE` keys the writer made: about this thread's `k`.
            let (map, key) = match j % 2 {
                0 => (m, (x >> 20) as i64 % OPS),
                _ => (q, k - (x >> 20) as i64 % QUEUE),
            };
            let got = w.core_method(map, "get", &[Value::int(key)], sp)?;
            sane &= match w.heap.get(got.as_obj().expect("an Option")) {
                Obj::Enum {
                    variant_id,
                    payload,
                } if *variant_id == crate::base::op::VID_SOME => {
                    let good = is_str(w, payload.get(0).expect("one value"));
                    seen.1 += usize::from(good);
                    good
                }
                Obj::Enum { .. } => true,
                _ => false,
            };
        }
        let walked = if k % 100 == 0 { m } else { q };
        if k % 100 == 0 || k % 10 == 1 {
            for pair in w.drain_iterable(Value::obj(walked), sp)? {
                sane &= match pair.as_obj().map(|h| w.heap.get(h)) {
                    Some(Obj::Tuple(kv)) => match kv[..] {
                        [k, v] => k.as_int_inline().is_some() && is_str(w, v),
                        _ => false,
                    },
                    _ => false,
                };
            }
        }
        Ok(sane)
    }
    let (faults, garbage, (reads, hits)) = share_handle(
        src,
        &["L", "M", "Q"],
        2,
        |i, w, g| {
            let shared = [g[0], g[1], g[2]];
            let (mut faults, mut garbage, mut seen) = (0usize, 0usize, (0usize, 0usize));
            let mut r = 0x9E37_79B9_7F4A_7C15u64;
            for k in 0..OPS {
                // The loop's back edge: a collection when one is due, else a safepoint, as
                // `run_until` does per instruction. Under stress only the writer asks for one per
                // op: a stop that both threads ask for each op runs their ops one at a time (each
                // asker waits out the other's op), and a race needs them to overlap.
                if (w.gc_stress && i == 0) || w.heap.should_collect() {
                    w.gc_collect();
                }
                w.gc_poll();
                r ^= r << 13;
                r ^= r >> 7;
                r ^= r << 17;
                let op = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    if i == 0 {
                        writer_op(w, shared, k)
                    } else {
                        reader_op(w, shared, k, r, &mut seen)
                    }
                }));
                match op {
                    Ok(Ok(true)) => {}
                    Ok(Ok(false)) => garbage += 1,
                    // A racy fault is the user's bug: count it and go on.
                    Ok(Err(_)) => faults += 1,
                    // M3.0a — a racy op gives its own fault, never a panic
                    // (`racy_container_ops_never_panic`).
                    Err(p) => {
                        let msg = p
                            .downcast_ref::<String>()
                            .map(String::as_str)
                            .or_else(|| p.downcast_ref::<&str>().copied())
                            .unwrap_or("");
                        panic!("a racy op panicked: {msg}");
                    }
                }
            }
            (faults, garbage, seen)
        },
        |root, g, results| {
            let (l, m) = (g[0], g[1]);
            // The race freed retired blocks: collections ran while the threads raced.
            assert!(root.gc_coord.epoch() > 0, "no collection ran in the race");
            root.collect();
            let Obj::List(items) = root.heap.get(l) else {
                panic!("L is a list")
            };
            let mut xs: Vec<i64> = items.iter().map(|v| v.as_int()).collect();
            xs.sort();
            assert_eq!(xs, (0..OPS).collect::<Vec<_>>(), "L holds each push once");
            let removed = |k: i64| k >= 4 && k % 7 == 4 && k + 3 < OPS;
            let want: Vec<i64> = (0..OPS).filter(|&k| !removed(k)).collect();
            let entries = match root.heap.get(m) {
                Obj::Map(md) => md.to_vec(),
                _ => panic!("M is a map"),
            };
            let mut keys: Vec<i64> = entries.iter().map(|e| e.1.as_int()).collect();
            keys.sort();
            assert_eq!(keys, want, "M holds each live key once");
            for (_, k, v) in entries {
                let hk = root.scalar_hash(k);
                let at = root.map_probe(m, hk, k, Span::RUNTIME).expect("a probe");
                // A position counts removed entries too, so read the entry it names.
                let hit = root.heap.get(m).as_map().and_then(|md| md.entry_at(at?));
                assert_eq!(hit, Some((hk, k, v)), "key {} probes to itself", k.as_int());
                let Obj::Str(s) = root.heap.get(v.as_obj().expect("a str")) else {
                    panic!("a str value")
                };
                assert_eq!(s.to_string(), k.as_int().to_string());
            }
            let queued: Vec<i64> = match root.heap.get(g[2]) {
                Obj::Map(md) => md.iter().map(|e| e.1.as_int()).collect(),
                _ => panic!("Q is a map"),
            };
            assert_eq!(
                queued,
                (OPS - QUEUE..OPS).collect::<Vec<_>>(),
                "Q's last keys"
            );
            let faults: usize = results.iter().map(|r| r.0).sum();
            let garbage: usize = results.iter().map(|r| r.1).sum();
            let seen = results
                .iter()
                .fold((0, 0), |a, r| (a.0 + r.2.0, a.1 + r.2.1));
            (faults, garbage, seen)
        },
    );
    assert_eq!(
        garbage, 0,
        "a read gave a value outside its type ({faults} faults)"
    );
    // The reader raced real data: it read `L` while it held elements and hit `M`'s keys.
    assert!(
        reads > 0 && hits > 0,
        "the reader found no data: {reads} L[i] reads, {hits} M hits"
    );
    // A racy fault is rare: at most 1% of one thread's ops (0 seen in the M2.5 runs).
    assert!(
        faults <= OPS as usize / 100,
        "{faults} faults in {OPS} ops a thread"
    );
}

/// Two threads set the items of one list by index, each its own half of the slots, so no two writes race:
/// each reads back what it wrote last, whatever the other stores next to it. The values are fresh strs,
/// numbers, `bool` and `()`, and the list starts as one of `bool` or of `()`, so the first set of another
/// type makes the side table (`vm/items.rs`) while the other thread writes. Run under
/// `CHEZZI_GC_STRESS=1` too.
#[test]
fn two_vms_set_disjoint_items_of_a_packed_list() {
    const N: usize = 64;
    const ROUNDS: u64 = 300;
    for (item, start) in [("false", Value::bool(false)), ("()", Value::nil())] {
        for round in 0..20u64 {
            let src = format!("L: List[Any] = [{item} for _ in 0..{N}]\n\nfn main() {{}}\nmain()");
            let collects = share_handle(
                src,
                &["L"],
                2,
                move |i, w, g| {
                    let (l, sp) = (g[0], Span::RUNTIME);
                    let mut mine: Vec<Option<String>> = vec![None; N];
                    let mut collects = 0;
                    let mut r = 0x9E37_79B9_7F4A_7C15u64 + 2 * round + i as u64;
                    for k in 0..ROUNDS {
                        w.gc_poll();
                        r ^= r << 13;
                        r ^= r >> 7;
                        r ^= r << 17;
                        let at = (r >> 20) as usize % (N / 2) * 2 + i;
                        let v = match r % 5 {
                            0 => Value::bool(true),
                            1 => Value::nil(),
                            2 => Value::int(k as i64),
                            _ => w.alloc_str(format!("s{k}")),
                        };
                        mine[at] = Some(w.stringify(v, sp, 0).expect("a text"));
                        let r = w.core_method(l, "set", &[Value::int(at as i64), v], sp);
                        assert!(r.expect("a set") == Value::bool(true));
                        if k % 16 == i as u64 {
                            w.gc_collect();
                            collects += 1;
                        }
                        for at in (i..N).step_by(2) {
                            let got = w.heap.get(l).as_list().expect("a list").get(at);
                            match &mine[at] {
                                Some(want) => {
                                    let got = w.stringify(got, sp, 0).expect("a text");
                                    assert_eq!(&got, want, "item {at} in step {k}");
                                }
                                None => assert!(got == start, "item {at} in step {k}"),
                            }
                        }
                    }
                    collects
                },
                |_, _, results| results.iter().sum::<usize>(),
            );
            assert!(collects > 10, "{collects} collections ran");
        }
    }
}

/// Two threads push, set, remove and clear one list, so it changes between bytes, words and a count while
/// each reads it and collections free the blocks it left. A racing write can be lost, but every read
/// gives one of the items that were put in. Run under `CHEZZI_GC_STRESS=1` too.
#[test]
fn two_vms_race_on_the_layout_of_one_list() {
    const OPS: u64 = 20_000;
    let src = "L: List[Any] = []\n\nfn main() {}\nmain()".to_string();
    let (garbage, collects) = share_handle(
        src,
        &["L"],
        2,
        |i, w, g| {
            let (l, sp) = (g[0], Span::RUNTIME);
            let (mut garbage, mut collects) = (0usize, 0usize);
            let mut r = 0x9E37_79B9_7F4A_7C15u64 + i as u64;
            for _ in 0..OPS {
                w.gc_poll();
                r ^= r << 13;
                r ^= r >> 7;
                r ^= r << 17;
                let v = [
                    Value::bool(true),
                    Value::nil(),
                    Value::int(41),
                    Value::obj(l),
                    w.alloc_str("ours".to_string()),
                ][(r >> 9) as usize % 5];
                match r % 16 {
                    // Runs of one type, so that packed lists grow.
                    0..=5 => {
                        for _ in 0..20 {
                            w.core_method(l, "push", &[v], sp).expect("a push");
                        }
                    }
                    6 => drop(w.core_method(l, "insert", &[Value::int(1), v], sp)),
                    7 => drop(w.core_method(l, "set", &[Value::int(0), v], sp)),
                    8 => drop(w.core_method(l, "try_remove", &[Value::int(0)], sp)),
                    9 => drop(w.core_method(l, "reverse", &[], sp)),
                    10 => {
                        while w.core_method(l, "len", &[], sp).expect("a len") != Value::int(0) {
                            w.core_method(l, "pop", &[], sp).expect("a pop");
                        }
                    }
                    11 => {
                        w.gc_collect();
                        collects += 1;
                    }
                    _ => {
                        let items = w.heap.get(l).as_list().expect("a list").to_vec();
                        garbage += (items.iter())
                            .filter(|&&x| {
                                let ours = x.as_bool() == Some(true) || x.is_nil();
                                !(ours
                                    || x == Value::int(41)
                                    || x == Value::obj(l)
                                    || x == Value::bool(false)
                                    || matches!(x.as_obj().map(|h| w.heap.get(h)),
                                        Some(Obj::Str(s)) if &**s == "ours"))
                            })
                            .count();
                    }
                }
            }
            (garbage, collects)
        },
        |_, _, results| {
            let g = results.iter().map(|r| r.0).sum::<usize>();
            (g, results.iter().map(|r| r.1).sum::<usize>())
        },
    );
    assert!(collects > 100, "{collects} collections ran in the race");
    assert_eq!(garbage, 0, "a read gave an item that no thread put in");
}

/// M3.0a C3 — a native that holds its host thread runs in the GC door, detached, so a stop does
/// not wait for it. Thread A calls one (`Kind::HostWait`, the kind that holds its thread in every
/// context; a `Kind::Blocking` native parks on the offload pool unless a host frame is under it)
/// on the shared list `L`; the native reads
/// `L` through `arg_str_list` a few times. Thread B, until A is done, overwrites `L[k]` with a new
/// str (the old one is unlinked), sorts `L` (the old block retires), allocates junk that a freed
/// slot can be reused for, and collects. The door copies the args out of the heap BEFORE it opens
/// (Go: `syscall.SlicePtrFromStrings` runs before `entersyscall`), so each read gives one list of
/// `s<n>` strs, and no read meets freed memory. Run under `CHEZZI_GC_STRESS=1` too.
#[test]
fn a_detached_native_reads_a_shared_list_without_uaf() {
    const OPS: i64 = 3_000;
    let src = "\
L: List[str] = []

fn main() {
    for i in 0..64 {
        L.push(\"s\" + \"{i}\")
    }
}
main()"
        .to_string();
    /// Reads its list arg 4 times; `false` when an element is not an `s<n>` str.
    fn probe(
        h: &mut dyn crate::native::Host,
    ) -> Result<crate::native::NativeRet, crate::native::HostError> {
        let mut sane = true;
        for _ in 0..4 {
            for s in h.arg_str_list(0)? {
                sane &= s
                    .strip_prefix('s')
                    .is_some_and(|n| n.parse::<i64>().is_ok());
            }
        }
        Ok(crate::native::NativeRet::Bool(sane))
    }
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (garbage, collects) = share_handle(
        src,
        &["L"],
        2,
        move |i, w, g| {
            let l = g[0];
            let sp = Span::RUNTIME;
            let (mut garbage, mut collects) = (0usize, 0usize);
            if i == 0 {
                for _ in 0..OPS {
                    w.gc_poll();
                    let r = w.invoke_native(
                        Value::nil(),
                        probe,
                        crate::native::Kind::HostWait,
                        vec![Value::obj(l)],
                        sp,
                    );
                    garbage += usize::from(r.expect("the probe runs") != Value::bool(true));
                }
                done.store(true, std::sync::atomic::Ordering::Release);
            } else {
                let mut k = 0i64;
                while !done.load(std::sync::atomic::Ordering::Acquire) {
                    let s = w.alloc_str(format!("s{k}"));
                    w.push(Value::obj(l));
                    w.push(Value::int(k % 64));
                    w.push(s);
                    w.set_index(false, sp).expect("a store");
                    if k % 4 == 0 {
                        w.core_method(l, "sort", &[], sp).expect("a sort");
                    }
                    // Junk that a freed slot of an unlinked str can be reused for.
                    for _ in 0..8 {
                        let j = w.alloc_str("junk".to_string());
                        w.heap.alloc(Obj::List(Items::from_slice(&[j])));
                    }
                    w.gc_collect();
                    collects += 1;
                    k += 1;
                }
            }
            (garbage, collects)
        },
        |_, _, results| {
            let g = results.iter().map(|r| r.0).sum::<usize>();
            (g, results.iter().map(|r| r.1).sum::<usize>())
        },
    );
    assert!(collects > 100, "B collected {collects} times while A ran");
    assert_eq!(
        garbage, 0,
        "a detached read gave a value that is not an s<n> str"
    );
}

/// M3.0a C6 — the print walk waits for a busy `Fd` through the GC door while it holds the
/// elements of the list it renders in a heap snapshot on its level (`display.rs`). Thread A sets
/// `outer[1]` to a new list `xs` and prints `outer = [W, xs]` while a plain thread holds `W`'s
/// lock in bursts (a write in progress), so the walk opens the door before it reaches `xs`; thread
/// B sets `outer[1] = 0` (`xs` is unlinked), allocates junk strs and collects. The walk's slots
/// root the snapshot, so it prints `xs` or `0`, never freed memory. Run under `CHEZZI_GC_STRESS=1` too.
#[test]
fn the_print_walk_roots_what_it_holds_across_a_door() {
    const PRINTS: usize = 100;
    let src = "\
import std._fd
W := _fd.console(1)

fn main() {}
main()"
        .to_string();
    let outer_ref = Arc::new(Mutex::new(None::<GcRef>));
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    // B's collections and A's finished prints: the lock holder's handshake.
    let collects = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let printed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (bad, doors) = share_handle(
        src,
        &["W"],
        2,
        move |i, w, g| {
            let sp = Span::RUNTIME;
            let ordering = std::sync::atomic::Ordering::SeqCst;
            let (mut bad, mut doors) = (Vec::new(), 0usize);
            if i == 0 {
                let Obj::Fd(core) = w.heap.get(g[0]) else {
                    panic!("W is an Fd")
                };
                let core = Arc::clone(core);
                let outer = w.heap.alloc(Obj::List(Items::from_slice(&[
                    Value::obj(g[0]),
                    Value::int(0),
                ])));
                w.push(Value::obj(outer));
                *outer_ref.lock().unwrap() = Some(outer);
                // Ends the other two loops on a panic too, so a failed print fails the test.
                struct Done<'a>(&'a std::sync::atomic::AtomicBool);
                impl Drop for Done<'_> {
                    fn drop(&mut self) {
                        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                }
                let _done = Done(&done);
                std::thread::scope(|s| {
                    // A write in progress: hold the lock until B collected 3 times, then let
                    // the print that waits on it finish before the next hold. The walk finds the
                    // lock busy and waits in the door while B unlinks and collects.
                    s.spawn(|| {
                        while !done.load(ordering) {
                            let g = core.inner.lock().unwrap();
                            let c0 = collects.load(ordering);
                            while !done.load(ordering) && collects.load(ordering) < c0 + 3 {
                                std::hint::spin_loop();
                            }
                            drop(g);
                            let p0 = printed.load(ordering);
                            while !done.load(ordering) && printed.load(ordering) == p0 {
                                std::hint::spin_loop();
                            }
                        }
                    });
                    // Until enough prints met a collection.
                    for p in 0..PRINTS * 1000 {
                        if doors >= PRINTS {
                            break;
                        }
                        w.gc_poll();
                        let xs = w
                            .heap
                            .alloc(Obj::List(Items::from_slice(&[Value::int(p as i64 + 1); 3])));
                        w.push(Value::obj(outer));
                        w.push(Value::int(1));
                        w.push(Value::obj(xs));
                        w.set_index(false, sp).expect("a store");
                        let before = w.gc_coord.epoch();
                        let text = w.stringify(Value::obj(outer), sp, 0).expect("a print");
                        printed.fetch_add(1, ordering);
                        doors += usize::from(w.gc_coord.epoch() != before);
                        let n = p + 1;
                        if text != format!("[Fd(open), [{n}, {n}, {n}]]") && text != "[Fd(open), 0]"
                        {
                            bad.push(text);
                        }
                    }
                    drop(_done);
                });
            } else {
                let outer = loop {
                    if let Some(o) = *outer_ref.lock().unwrap() {
                        break o;
                    }
                    w.gc_poll();
                    std::thread::yield_now();
                };
                while !done.load(ordering) {
                    w.push(Value::obj(outer));
                    w.push(Value::int(1));
                    w.push(Value::int(0));
                    w.set_index(false, sp).expect("a store");
                    // Junk that a freed slot of the unlinked list can be reused for.
                    for _ in 0..8 {
                        w.alloc_str("junk".to_string());
                    }
                    w.gc_collect();
                    collects.fetch_add(1, ordering);
                }
            }
            (bad, doors)
        },
        |_, _, results| {
            let doors = results.iter().map(|r| r.1).sum::<usize>();
            let bad: Vec<String> = results.into_iter().flat_map(|r| r.0).collect();
            (bad, doors)
        },
    );
    assert!(doors >= PRINTS, "{doors} prints met a collection");
    assert!(
        bad.is_empty(),
        "{} prints gave wrong text: {:?}",
        bad.len(),
        &bad[..bad.len().min(3)]
    );
}

/// M3.0a — a racy container op never panics (Go: an index out of range is a panic that `recover`
/// catches; here it is the op's own `RuntimeError`). The grid: thread A shrinks and regrows the
/// shared `L`, `M`, `S` and `BA` (pop, remove, sort, reverse, map and set remove, bytearray pop
/// and reverse) while thread B runs each read or write op of the family on them, 10,000 rounds,
/// each op under `catch_unwind`. Every op gives a value or a `RuntimeError`, never a Rust panic.
/// Run under `CHEZZI_GC_STRESS=1` too.
#[test]
fn racy_container_ops_never_panic() {
    const OPS: i64 = 10_000;
    let src = "\
L: List[int] = [1, 2, 3]
M: Map[int, int] = {1: 1, 2: 2}
S: Set[int] = Set.from_iter([1, 2])
BA := bytearray.from_iter(b\"abc\")
R := 1..3
BIG: List[int] = []

fn main() {
    for i in 0..100000 {
        BIG.push(i)
    }
}
main()
C := BIG.iter()"
        .to_string();
    type Op = fn(&mut Vm, &[GcRef], i64) -> Result<(), RuntimeError>;
    fn method(w: &mut Vm, h: GcRef, m: &str, args: &[Value]) -> Result<Value, RuntimeError> {
        if matches!(w.heap.get(h), Obj::ByteArray(_)) {
            let m = crate::base::builtin_method::BytearrayMethod::from_name(m)
                .expect("a bytearray method");
            w.bytearray_method(h, m, args, Span::RUNTIME)
        } else {
            w.core_method(h, m, args, Span::RUNTIME)
        }
    }
    fn len_of(w: &mut Vm, h: GcRef) -> Result<i64, RuntimeError> {
        Ok(method(w, h, "len", &[])?.as_int())
    }
    fn index(w: &mut Vm, h: GcRef, k: Value) -> Result<(), RuntimeError> {
        w.push(Value::obj(h));
        w.push(k);
        w.get_index(false, Span::RUNTIME)?;
        w.pop();
        Ok(())
    }
    fn store(w: &mut Vm, h: GcRef, k: Value, v: Value) -> Result<(), RuntimeError> {
        w.push(Value::obj(h));
        w.push(k);
        w.push(v);
        w.set_index(false, Span::RUNTIME)
    }
    fn slice(w: &mut Vm, h: GcRef, r: GcRef) -> Result<(), RuntimeError> {
        w.push(Value::obj(h));
        w.push(Value::obj(r));
        w.slice_range(false, Span::RUNTIME)?;
        w.pop();
        Ok(())
    }
    fn contains(w: &mut Vm, h: GcRef, x: Value) -> Result<(), RuntimeError> {
        w.push(x);
        w.push(Value::obj(h));
        w.op_contains(false, Span::RUNTIME)?;
        w.pop();
        Ok(())
    }
    fn call(w: &mut Vm, h: GcRef, m: &str, args: &[Value]) -> Result<(), RuntimeError> {
        method(w, h, m, args).map(|_| ())
    }
    fn iterate(w: &mut Vm, h: GcRef) -> Result<(), RuntimeError> {
        w.drain_iterable(Value::obj(h), Span::RUNTIME).map(|_| ())
    }
    /// `c.next()` on the shared cursor `c`.
    fn step(w: &mut Vm, c: GcRef) -> Result<(), RuntimeError> {
        w.push(Value::obj(c));
        // An `Obj::Iter` receiver never reads its site; 0 is a real one (the prelude has calls).
        let next = w
            .program
            .methods
            .names()
            .get("next")
            .expect("an id for next");
        w.do_method_call(next, 0, 0, Span::RUNTIME)?;
        w.pop();
        Ok(())
    }
    let (l, m, s, ba, r) = (0, 1, 2, 3, 4);
    let reads: Vec<(&'static str, Op)> = vec![
        ("L[len-1]", |w, g, _| {
            let n = len_of(w, g[0])?;
            index(w, g[0], Value::int(n - 1))
        }),
        ("L[-1]", |w, g, _| index(w, g[0], Value::int(-1))),
        ("L[R]", |w, g, _| slice(w, g[0], g[4])),
        ("for x in L", |w, g, _| iterate(w, g[0])),
        ("x in L", |w, g, k| contains(w, g[0], Value::int(k % 4))),
        ("L.index_of", |w, g, k| {
            call(w, g[0], "index_of", &[Value::int(k % 4)])
        }),
        ("L.first", |w, g, _| call(w, g[0], "first", &[])),
        ("L.last", |w, g, _| call(w, g[0], "last", &[])),
        ("L.min", |w, g, _| call(w, g[0], "min", &[])),
        ("L.max", |w, g, _| call(w, g[0], "max", &[])),
        ("L.sum", |w, g, _| call(w, g[0], "sum", &[])),
        ("L.copy", |w, g, _| call(w, g[0], "copy", &[])),
        ("L.unique", |w, g, _| call(w, g[0], "unique", &[])),
        ("L.dedup", |w, g, _| call(w, g[0], "dedup", &[])),
        ("L.reversed", |w, g, _| call(w, g[0], "reversed", &[])),
        ("L.chunk", |w, g, _| {
            call(w, g[0], "chunk", &[Value::int(2)])
        }),
        ("L.windows", |w, g, _| {
            call(w, g[0], "windows", &[Value::int(2)])
        }),
        ("L[len-1] = v", |w, g, k| {
            let n = len_of(w, g[0])?;
            store(w, g[0], Value::int(n - 1), Value::int(k % 4))
        }),
        ("L.remove(len-1)", |w, g, _| {
            let n = len_of(w, g[0])?;
            call(w, g[0], "remove", &[Value::int(n - 1)])
        }),
        ("L.insert(len)", |w, g, k| {
            let n = len_of(w, g[0])?;
            call(w, g[0], "insert", &[Value::int(n), Value::int(k % 4)])
        }),
        ("M.get", |w, g, k| {
            call(w, g[1], "get", &[Value::int(k % 8)])
        }),
        ("M[k]", |w, g, k| index(w, g[1], Value::int(k % 8))),
        ("M[k] = v", |w, g, k| {
            store(w, g[1], Value::int(k % 8), Value::int(k))
        }),
        ("k in M", |w, g, k| contains(w, g[1], Value::int(k % 8))),
        ("M.remove", |w, g, k| {
            call(w, g[1], "remove", &[Value::int(k % 8)])
        }),
        ("M.items", |w, g, _| call(w, g[1], "items", &[])),
        ("M.copy", |w, g, _| call(w, g[1], "copy", &[])),
        ("for k in M", |w, g, _| iterate(w, g[1])),
        ("S.contains", |w, g, k| {
            call(w, g[2], "contains", &[Value::int(k % 8)])
        }),
        ("x in S", |w, g, k| contains(w, g[2], Value::int(k % 8))),
        ("S.remove", |w, g, k| {
            call(w, g[2], "remove", &[Value::int(k % 8)])
        }),
        ("S.insert", |w, g, k| {
            call(w, g[2], "insert", &[Value::int(k % 8)])
        }),
        ("for x in S", |w, g, _| iterate(w, g[2])),
        ("BA[len-1]", |w, g, _| {
            let n = len_of(w, g[3])?;
            index(w, g[3], Value::int(n - 1))
        }),
        ("BA[R]", |w, g, _| slice(w, g[3], g[4])),
        ("BA[len-1] = b", |w, g, k| {
            let n = len_of(w, g[3])?;
            store(w, g[3], Value::int(n - 1), Value::int(k % 128))
        }),
        ("b in BA", |w, g, k| contains(w, g[3], Value::int(k % 128))),
        ("for b in BA", |w, g, _| iterate(w, g[3])),
        ("BA.copy", |w, g, _| call(w, g[3], "copy", &[])),
        ("BA.reversed", |w, g, _| call(w, g[3], "reversed", &[])),
        ("C.next", |w, g, _| step(w, g[5])),
    ];
    let reads = Arc::new(reads);
    let names: Vec<&'static str> = reads.iter().map(|(n, _)| *n).collect();
    let panics = share_handle(
        src,
        &["L", "M", "S", "BA", "R", "C"],
        2,
        move |i, w, g| {
            let _ = (l, m, s, ba, r);
            let mut panics: Vec<(&'static str, String)> = Vec::new();
            let sp = Span::RUNTIME;
            for k in 0..OPS {
                if (w.gc_stress && i == 0) || w.heap.should_collect() {
                    w.gc_collect();
                }
                w.gc_poll();
                let run = run_catching;
                if i == 0 {
                    // Shrink to empty and regrow, so a read meets a `len` that just dropped.
                    run(
                        w,
                        "A",
                        &|w| {
                            for x in 0..4 {
                                call(w, g[0], "push", &[Value::int(x)])?;
                                call(w, g[1], "insert", &[Value::int(x + k % 4), Value::int(x)])?;
                                call(w, g[2], "insert", &[Value::int(x + k % 4)])?;
                                call(w, g[3], "push", &[Value::int(x + 97)])?;
                            }
                            match k % 4 {
                                0 => call(w, g[0], "sort", &[])?,
                                1 => call(w, g[0], "reverse", &[])?,
                                2 => call(w, g[3], "reverse", &[])?,
                                _ => {
                                    let _ = call(w, g[0], "remove", &[Value::int(0)]);
                                }
                            }
                            while len_of(w, g[0])? > 0 {
                                call(w, g[0], "pop", &[])?;
                            }
                            for x in 0..8 {
                                call(w, g[1], "remove", &[Value::int(x)])?;
                                call(w, g[2], "remove", &[Value::int(x)])?;
                            }
                            while len_of(w, g[3])? > 0 {
                                call(w, g[3], "pop", &[])?;
                            }
                            // Two threads step one cursor.
                            for _ in 0..4 {
                                step(w, g[5])?;
                            }
                            Ok(())
                        },
                        &mut panics,
                    );
                } else {
                    for (name, op) in reads.iter() {
                        run(
                            w,
                            name,
                            &|w| op(w, g, k).map(|_| ()).or(Ok(())),
                            &mut panics,
                        );
                    }
                }
                let _ = sp;
            }
            panics
        },
        |_, _, results| results.into_iter().flatten().collect::<Vec<_>>(),
    );
    let by_op = panics_by_op(panics);
    assert!(by_op.is_empty(), "panics by op (of {names:?}): {by_op:#?}");
}

/// Run `op` on `w` under `catch_unwind`; a panic is recorded in `panics` under `name`, with its
/// message. The racy-op grids use it, so one op's panic does not end the round.
fn run_catching(
    w: &mut Vm,
    name: &'static str,
    op: &dyn Fn(&mut Vm) -> Result<(), RuntimeError>,
    panics: &mut Vec<(&'static str, String)>,
) {
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| op(w)));
    if let Err(p) = r {
        let msg = p
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()))
            .unwrap_or_default();
        panics.push((name, msg));
    }
}

/// The recorded panics, one row per op: its name, its count, and its first message.
fn panics_by_op(panics: Vec<(&'static str, String)>) -> Vec<(&'static str, usize, String)> {
    let mut by_op: Vec<(&str, usize, String)> = Vec::new();
    for (name, msg) in panics {
        match by_op.iter_mut().find(|e| e.0 == name) {
            Some(e) => e.1 += 1,
            None => by_op.push((name, 1, msg)),
        }
    }
    by_op
}

/// M3.0b — a shared object's in-place fields are atomic slots, so a racing reader never sees a
/// torn header, a freed buffer or a VM panic (Go parity: a race gives a wrong value or a fault).
/// The grid, one row per field family that an op mutates in place: thread A writes each family
/// (a field of the inline struct `SP` and of the spilled struct `SQ`, a fresh `str` into each, the
/// cursor `C`'s position, the captured cell behind `CT`, and a new name in the module the globals
/// live in), while thread B reads the same objects (field get, `str`, `==`, hash, `next`, a
/// drain of `C`, a module member read), 10,000 rounds, each op under `catch_unwind`. Run under
/// `CHEZZI_GC_STRESS=1` too.
#[test]
fn shared_object_mutation_grid() {
    const OPS: i64 = 10_000;
    let src = "\
struct P {
    a: int
    b: str
}

struct Q {
    a: int
    b: int
    c: int
    d: str
}

struct Ctr {
    inc: fn()
    get: fn() -> int
}

fn make() -> Ctr {
    n := 0
    fn inc() {
        n = n + 1
    }
    fn get() -> int {
        return n
    }
    return Ctr(inc, get)
}

SP := P(1, \"x\")
SQ := Q(1, 2, 3, \"y\")
CT := make()
F := make
BIG: List[int] = []

fn main() {
    for i in 0..100000 {
        BIG.push(i)
    }
}
main()
C := BIG.iter()"
        .to_string();
    type Op = fn(&mut Vm, &[GcRef], i64) -> Result<(), RuntimeError>;
    const SP: usize = 0;
    const SQ: usize = 1;
    const CT: usize = 2;
    const F: usize = 3;
    const C: usize = 4;
    fn field(w: &mut Vm, h: GcRef, name: &str) -> Result<Value, RuntimeError> {
        w.push(Value::obj(h));
        w.get_field(name, NO_IC, Span::RUNTIME)?;
        Ok(w.pop())
    }
    fn set(w: &mut Vm, h: GcRef, name: &str, v: Value) -> Result<(), RuntimeError> {
        w.push(Value::obj(h));
        w.push(v);
        w.set_field(name, NO_IC, Span::RUNTIME)
    }
    /// A fresh `str`, published by the field store that follows.
    fn fresh(w: &mut Vm, k: i64) -> Value {
        Value::obj(w.heap.alloc(Obj::Str(format!("s{k}").as_str().into())))
    }
    fn call_field(w: &mut Vm, h: GcRef, name: &str) -> Result<(), RuntimeError> {
        let f = field(w, h, name)?;
        w.invoke_value(f, vec![], Span::RUNTIME).map(|_| ())
    }
    fn step(w: &mut Vm, c: GcRef) -> Result<(), RuntimeError> {
        w.push(Value::obj(c));
        // An `Obj::Iter` receiver never reads its site; 0 is a real one (the prelude has calls).
        let next = w
            .program
            .methods
            .names()
            .get("next")
            .expect("an id for next");
        w.do_method_call(next, 0, 0, Span::RUNTIME)?;
        w.pop();
        Ok(())
    }
    fn render(w: &mut Vm, h: GcRef) -> Result<(), RuntimeError> {
        w.stringify(Value::obj(h), Span::RUNTIME, 0).map(|_| ())
    }
    /// The module the globals live in: the home of the global fn `F`.
    fn home(w: &Vm, g: &[GcRef]) -> GcRef {
        match w.heap.get(g[F]) {
            Obj::Func { home, .. } => *home,
            _ => unreachable!("F is a fn"),
        }
    }
    let reads: Vec<(&'static str, Op)> = vec![
        ("SP.a", |w, g, _| field(w, g[SP], "a").map(|_| ())),
        ("SP.b", |w, g, _| field(w, g[SP], "b").map(|_| ())),
        ("SQ.a", |w, g, _| field(w, g[SQ], "a").map(|_| ())),
        ("SQ.d", |w, g, _| field(w, g[SQ], "d").map(|_| ())),
        ("\"{SP}\"", |w, g, _| render(w, g[SP])),
        ("\"{SQ}\"", |w, g, _| render(w, g[SQ])),
        ("SP == SP", |w, g, _| {
            w.values_equal(Value::obj(g[SP]), Value::obj(g[SP]));
            Ok(())
        }),
        ("SQ == SQ", |w, g, _| {
            w.values_equal(Value::obj(g[SQ]), Value::obj(g[SQ]));
            Ok(())
        }),
        ("hash(SP)", |w, g, _| {
            w.hash_value(Value::obj(g[SP]), Span::RUNTIME).map(|_| ())
        }),
        ("hash(SQ)", |w, g, _| {
            w.hash_value(Value::obj(g[SQ]), Span::RUNTIME).map(|_| ())
        }),
        ("CT.get()", |w, g, _| call_field(w, g[CT], "get")),
        ("\"{CT}\"", |w, g, _| render(w, g[CT])),
        ("C.next", |w, g, _| step(w, g[C])),
        ("\"{C}\"", |w, g, _| render(w, g[C])),
        ("for x in C", |w, g, k| {
            if k == OPS / 2 {
                w.drain_iterable(Value::obj(g[C]), Span::RUNTIME)?;
            }
            Ok(())
        }),
        ("mod.F", |w, g, _| {
            let m = home(w, g);
            field(w, m, "F").map(|_| ())
        }),
        ("\"{mod}\"", |w, g, _| {
            let m = home(w, g);
            render(w, m)
        }),
    ];
    let reads = Arc::new(reads);
    let names: Vec<&'static str> = reads.iter().map(|(n, _)| *n).collect();
    let panics = share_handle(
        src,
        &["SP", "SQ", "CT", "F", "C"],
        2,
        move |i, w, g| {
            let mut panics: Vec<(&'static str, String)> = Vec::new();
            for k in 0..OPS {
                if (w.gc_stress && i == 0) || w.heap.should_collect() {
                    w.gc_collect();
                }
                w.gc_poll();
                if i == 0 {
                    run_catching(
                        w,
                        "A",
                        &|w| {
                            set(w, g[SP], "a", Value::int(k))?;
                            let s = fresh(w, k);
                            set(w, g[SP], "b", s)?;
                            set(w, g[SQ], "a", Value::int(k))?;
                            let s = fresh(w, k);
                            set(w, g[SQ], "d", s)?;
                            for _ in 0..4 {
                                step(w, g[C])?;
                            }
                            call_field(w, g[CT], "inc")?;
                            let m = home(w, g);
                            w.module_define(m, &format!("n{k}"), Value::int(k));
                            Ok(())
                        },
                        &mut panics,
                    );
                } else {
                    for (name, op) in reads.iter() {
                        run_catching(w, name, &|w| op(w, g, k).or(Ok(())), &mut panics);
                    }
                }
            }
            panics
        },
        |_, _, results| results.into_iter().flatten().collect::<Vec<_>>(),
    );
    let by_op = panics_by_op(panics);
    assert!(by_op.is_empty(), "panics by op (of {names:?}): {by_op:#?}");
}

/// A shared one-character string lives while only the run's table holds it.
#[test]
fn a_shared_character_survives_a_collection() {
    let program = crate::compiler::compile_source("print(1)\n").expect("compiles");
    let mut vm = Vm::new(Arc::new(program));
    let a = vm.alloc_char('a');
    vm.collect();
    // A swept slot is the first one the next allocation takes.
    let other = vm.alloc_str("other".to_string());
    assert_eq!(vm.display(a), "a");
    assert_eq!(vm.display(other), "other");
    assert_eq!(vm.alloc_char('a').to_bits(), a.to_bits());
}

/// The string of a literal lives while only the run's table holds it.
#[test]
fn a_literal_survives_a_collection() {
    let program = crate::compiler::compile_source("print(\"hello\")\n").expect("compiles");
    let n = program.literals.iter().position(|l| &*l.text == "hello");
    let n = n.expect("the literal") as u32;
    let mut vm = Vm::new(Arc::new(program));
    let hello = vm.const_str(n);
    vm.collect();
    // A swept slot is the first one the next allocation takes.
    let other = vm.alloc_str("other".to_string());
    assert_eq!(vm.display(hello), "hello");
    assert_eq!(vm.display(other), "other");
    assert_eq!(vm.const_str(n).to_bits(), hello.to_bits());
}
