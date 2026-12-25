# Special cases in the language — audit of 2026-10-11

The owner's rule: the language stays consistent. A special case is a place where one construct, type or
name gets its own rule instead of the general one. Each special case is a future bug: the next feature is
added beside it, and the two rules drift apart. Bug-hunt wave 23 found five P0 of this kind.

This page is the map: the unifying rules, the owner's decisions, and the findings still open. Six agents
built it on main at `32808a80` from about 4,000 programs; ✔ marks a result the monitor re-ran, and each
ancestor result comes from a program that was run (CPython 3.14, rustc, go). The full audit text is in git.

Nothing here is a ticket unless the "Status" column names one.

| Class | Meaning |
|---|---|
| A | documented as deliberate, with a reason |
| B | a restriction with no stated reason |
| C | inconsistent: the rule is not applied uniformly, or the diagnostic is false, or check passes and the run faults |
| D | differs from the owning ancestor and is not documented |

## The pattern

> A capability ("can this be iterated", "can this be added", "is this the receiver", "does the next line
> continue this expression") is decided by a hand-written list in each place that needs it. The lists were
> written at different times and name different members.

Size of that shape at audit time:

| What | Count |
|---|---|
| tests of a user-facing name by string (`== "push"`, `"str" =>`) in non-test code | 509 (checker 229, vm 226, native 33, compiler 20, parser 1) |
| `match` arms on a builtin type in the checker | 888 |
| capabilities decided in more than one place, with the places disagreeing | 11 of 15 (iterable, indexable, index-assign, sliceable, membership, equatable, stringable, addable, "has method m", callable as a value, copyable) |
| capabilities with one decider | 4 (orderable, hashable, truthy, sendable; M3.5 deleted sendable) |

Since the audit, wave 24 F4 (2026-11-14) gave "has method m" and copyable one decider each: a type's
method set is its declaration (`Checker::declares_member`) plus its intrinsic methods
(`Checker::intrinsic_method`), and `copy` exists only when declared.

## Unifying rules

Each rule removes a cluster of special cases. "Decision" says whether the owner must choose language
behaviour before a ticket can be written. Status as of 2026-10-16. A "re-run 2026-10-16" note names the findings that were run again on that
day's binary.

| # | Rule | Removes | Status | Decision needed |
|---|---|---|---|---|
| U1 | The `}` ends a block expression. An `else` belongs to the header or value whose `}` stands before it, on the same line or the next; on the next line it never belongs to a `:` body | Family A of wave 23, S1-1, S1-2 | TICKET-249 (landed) | no (owner, 2026-12-24: braces decide; before that, indentation) |
| U2 | A hook is the method that satisfies the builtin protocol; a declared type with methods is one kind (struct and enum alike) | Family D of wave 23, enum half-hooks, `List.from_iter(s)` for a bounded parameter | TICKET-250 (done) | no |
| U3 | A receiver is the first parameter of a method and nothing else | the `self` universal cast (P0) | TICKET-250 (note added) | no (owner: `self` is the special word) |
| U4 | An un-hinted `?x` is a carrier from creation; a wrapper holds its operand | Families B and C of wave 23 | TICKET-248, TICKET-247 (landed) | no |
| U5 | An operator accepts a type exactly when the type satisfies the operator's protocol; builtin types declare their protocols like user types | `in`/`Contains`, `+`/`Add`, `==`/`Eq`, display/`Stringable`, sibling-type holes | TICKET-257 (landed); re-run 2026-10-16; `false < true`, `bytes.zeroed(2)`, `"ab" * 3` (now `.repeat`) and `match 1.5` landed 2026-11-03; still open: `{1, 2}.map(f)` (enum `.copy()` settled by wave 24 F4: `copy` exists only when declared) | decided, see below |
| U6 | One iteration source: `for`, comprehensions, `List()`/`Set()`/`Map()`, destructuring and `Iterable` ask one function | range, channel, Set of tuples, std containers, `std.iter` | TICKET-253 (ranges), TICKET-257 (channels) | decided, see below |
| U7 | A range is a value | every "a range is only valid as" site, `range()`, slice spelling | TICKET-253, TICKET-254 (landed) | decided, see below |
| U8 | A block expression is an expression wherever layout exists, and layout exists inside brackets and interpolation holes | `match`/`recover` rejected inside brackets, parameter default against field default, inline fn body against lambda body, line breaks in a hole | TICKET-260 (landed); re-run 2026-10-16: still open a line break inside a hole | decided, see below |
| U9 | One pattern grammar at every binding site; a bare tuple is a tuple wherever an expression list ends a statement | destructuring differences, `return a, b`, 1-tuple types | TICKET-257 (map pairs only); re-run 2026-10-16: bare tuples fixed; 1-tuple fixed by TICKET-273 | decided, see below |
| U10 | A function is a function: one parameter-list grammar and one "is a value" rule for every callable | defaults/variadics/generics by function kind, constructors and builtins as values | TICKET-259 ("a type name is never a value") | decided, see below |
| U11 | A boundary block (`spawn`, `defer`, `recover`, generator body) states once what may cross it | six separate checks, three message families | closed 2026-11-02: one table, `boundary::RULES` (`checker/boundary.rs`), and one message shape; an `else` guard is no construct of its own (its leaving statement decides); `tests/boundary_grid.rs` runs every cell | no |
| U12 | The string / hole seam has one owner: the hole scanner sees what was written, not what escapes produced | escapes live as syntax, nested literals unescaped twice | TICKET-252 (landed) | no |
| U13 | One name-resolution rule and one reserved set | user type named like a builtin, std import against user import, "unknown name 'str'" | `ea2ecda3`, `b19dab23`, `8c90e406` (a declaration shadows a builtin; one reserved set; one binding per name); re-run 2026-10-16: still open a divergent fn (`panic` inside) is not bottom-typed | small |
| U14 | A physical line has one definition | CRLF blank line, CRLF in strings, tab on a blank line | TICKET-271 (CRLF, landed); a whitespace-only line with a tab, or one with a tab then a comment, is blank (2026-11-03, CPython runs both) | no |
| U15 | Derive rules are stated once | hashable derivation, compound assignment in place, `for a, b in map` by static type | TICKET-258 (compound assignment) | decided, see below |
| U16 | Collection method conventions | `contains` against `has`, `remove` return shapes, miss behaviour | TICKET-257 (`contains`) | partly decided, see below |
| U17 | `head[X]` has one reading, decided once | exponential check on `.m[T](../..)` chains, `t.0[i](5)` | fixed: `t.0[i](5)` (fact 4) and the chain (TICKET-269, 2026-10-19: the probe infers a value receiver once and hands it to the reading; 24 links check in 24 ms on the debug binary) | no |
| U18 | Syntax-tree walkers are exhaustive (no wildcard arm) | generator ban bypass through `assert` | TICKET-251 (the lint) | no |

## Owner design decisions (2026-10-12)

These settle rules U5 to U10, U15 and U16. Ancestor output is from programs that were run.

| Rule | Decision |
|---|---|
| U5 | An operator requires its protocol. `a in b` requires `b: Contains[A]`; `for a in b` requires `b: Iterable[A]`. Builtin types declare their protocols like user types, with conditions where needed (`List[T]: Contains[T] where T: Eq`). |
| U6, U7 | A range is a value of type `Range`. `a..b` and `a..=b` (inclusive, as Rust) build one. Fields: `start: int?`, `end: int?`, `step: int = 1`, `inclusive: bool = false`. The literal with `.by(step)` and the raw constructor build the same value (`(0..3).by(2) == Range(?0, ?3, 2)`), and every rule is a rule about the value, not the spelling. Open ends `..b` and `a..` exist for slices. `Range` satisfies `Iterable[int]` (not `Iterator`: one range can be iterated twice) and `Contains[int]`. The literal has no step syntax; `.by(step)` sets one (`(a..b).by(c)`). `range()` is deleted: `range(n)` becomes `0..n`, `range(a, b, c)` becomes `(a..b).by(c)`, and a use that needs a list writes `List.from_iter(0..n)`. |
| U7, slices | `xs[a..b]` replaces `xs[a:b]`. A type is sliceable through `Slice` with `slice(self, r: Range)`. Open ends: `xs[..2]`, `xs[3..]`. Negative bounds stay (`xs[-2..]`). `xs[::-1]` becomes `xs.reversed()`. A stepped range slices: `xs[(0..10).by(2)]` obeys the step, so no new method is needed. Out-of-range bounds clamp as CPython. No `r[i]` on a `Range`; `Range` is `Eq` and `Hashable`. `..` binds below arithmetic and above comparison and `in`. |
| U7, open ends | `for i in 5..` is lazy and legal; at the top of `int` it faults with the integer-overflow fault. The collectors do not test for a range: `List.from_iter(5..)` behaves as `List` of any infinite iterator does and runs until memory ends (Rust does the same). The rules live in `Range`'s own methods: `.len()` on a range with a missing bound faults, and a range with no start cannot be iterated. Open ends work in a slice and with `in`. A general memory fault (CPython raises `MemoryError`) is a possible later feature, not planned. |
| U7, negative bounds | A negative bound means "count from the end" in every slice form. One function resolves a `Range` against a length `n`: a missing start is 0 and a missing end is `n`; a negative bound `b` becomes `b + n`; an inclusive end adds 1 after that; both bounds clamp to `0..n`; start >= end gives an empty result. `xs[0..=-1]` is the whole list. A plain index stays strict: `xs[-4]` faults. Rust has no negative index; CPython owns this rule. |
| U16, reverse | `reversed()` returns a new value on `List`, `str`, `bytes`, `bytearray`. `reverse()` changes in place and exists on `List` and `bytearray` only. `str.reverse()` is deleted. |
| U6, channels | `Channel[T]` satisfies `Iterable[T]`. `for v in ch` ends when the channel is closed and empty; `List.from_iter(ch)` blocks until then (Rust: `rx.iter().collect()`). The comprehension veto and the `for`-only arms go away. |
| U8 | A block expression is legal in value position only: the right side of `:=`, `=`, `return`, `yield`, and the one expression after any `:` (`if c: match n { … }`, a lambda or fn body, an arm). The `if` form is an expression only on one line (`if a: b else: c`, with `elif`); an `if` with a `{ }` block is a statement, because a Chezzi block has no tail value. A `match` used as a value has expression arms. Open: the `recover` block (see below). |
| U9 | One unpacking grammar at `:=`, `for`, comprehensions and `match`. No outer parentheses (`a, b := t`, as Python); a nested pattern takes parentheses (`a, (b, c) := t`); `_` skips a slot; a bare tuple is a tuple at the end of a statement (`return a, b`, `x := 1, 2`). Only shapes whose size the checker knows unpack outside `match`: tuples and struct fields. No list unpack and no `*rest`. An enum variant unpacks in `match` only. |
| U10 | A type name is never a value. A parameter of type `fn(T) -> U` accepts a function; `xs.map(MyStruct)`, `xs.map(E.Variant)` and `xs.map(str)` are errors that say the name is a type, and the user writes `fn(e): MyStruct(e)`. |
| U15 | An operator returns a new value and never mutates an operand, for every builtin and std type. `x OP= v` means `x = x OP v` for every type; `xs += [v]` no longer mutates in place (this reverses DEC-015 and DEC-032). In-place change is a method: `xs.push(v)`, `xs.extend(ys)`. A user type can break the rule; the docs state it as a convention. |
| U16 | One name per job across collections, so that each collection satisfies the protocol. Membership is `contains` (149 uses against 56 of `.has`). A full table for `remove`, miss behaviour and `reverse` is still to be drafted. |
| Sibling types | `bytes` gets what `str` has: `+`, `<`, `in` (CPython: `b'ab'`, `True`, `True`). |
| Interpolation (TICKET-252, merged) | The same quote is legal inside a hole; a backslash in hole code is an error; the first `:` outside brackets starts the format spec. An `extern` library name takes no hole. |

**Range subscripts (decided 2026-10-13).**

- A type that declares both `slice(self, r: Range)` and `index(self, k: Range)` is a declaration error:
  `x[r]` would be ambiguous. No precedence rule. A `Map` with range keys has no `slice`, so `m[0..3]`
  is a key lookup.
- "Inclusive" means "include the end value" for each step direction: `List.from_iter((2..=0).by(-1))` is `[2, 1, 0]`, and a slice selects the positions the range yields.
- `g[0..2].push([9])` changes a temporary copy that the program drops. It gets one warning (`'push'
  changes a temporary copy; the result is dropped`, TICKET-254) at top level and inside a spawned
  function alike. `s.get().push(2)` gets no warning: `get()`
  returns the box's live value (M3.3).

**`recover` (decided 2026-10-12).** The block form (`recover { … }`) has no
tail value: its type is `!` (`None!`, "the error, or nothing"), like Rust's `Result<(), Error>`. The
inline form `recover: expr` has type `T!` (the value, or the error). To take a value out of a block,
assign inside it. At audit time the last expression of a block was its value (`s := recover` +
`x := 10` + `x / 2` gave `5`, type `int!`); the repo had 144 block uses and 360 inline uses, and the
number of blocks that read a tail value was not measured. `None` in `None!` means "returns nothing": it
is not a value type (`x: None = None` is an error), `None?` is not a type, and success is a bare
`return`. Docs and diagnostics use the short spelling `!` for this type.

## Owner design decisions (2026-11-09, bug hunt wave 24)

Decided before any fix. Families, repros and sites: `~/.claude/plans/2026-11-09-bug-hunt-w24/report.md`
(per-family notes in `families/F<n>.md`, repros in `~/.cache/w24-repros/`). No ticket filed yet.

| Family | Decision | Ancestor (run) |
|---|---|---|
| F1 cut and verdict | Replaced 2026-11-16/17 by the one global deadlock check (plan `2026-11-17-checkdead`). A run deadlocks only when every task is blocked: `deadlock: every task is blocked`, every task listed at its wait, always fatal, no `recover` catches it. A lock cycle (write or read guard) and a task re-entering its own guard block and are reported by that check, not by a fault of their own (owner, 2026-11-16). A partial deadlock hangs, as in Go. Q3 closed: the report lists every task at a join (`waiting for a nursery join`, `waiting for an Executor join`), as Go lists `WaitGroup.Wait` (owner, 2026-11-17). Q4 closed: `CUT` is kept only for a guard held by a task dropped at a `chezzi test` per-test deadlock; a cancel of a holder releases its guard as it unwinds and publishes its partial change, as a Go `defer mu.Unlock()` does (owner, 2026-11-17). | Go: `fatal error: all goroutines are asleep - deadlock!` |
| F2 `parallel` defer order | A level's body `defer`s run before its children are cancelled and joined on every non-normal exit (fault, `?`, `return`, `break`/`continue`, cancel), wherever the `recover` sits. Normal fall-through keeps the order of 43cdc74e (after the join). | Go `defer` + `wg.Wait`, Python `TaskGroup` + `finally`: cleanup first in both shapes |
| F3 names | `Self` is a keyword (`struct Self` is an error). Inside a method `Self(...)` and `Self.m()` are values. Compiler temps use the private `$` names (`__opt{n}` / `__optrecv{n}` go). Every binder kind hides a full module path (`match` bare capture, `else` err name, nested `fn` included), as `14-imports.md` says. The no-inference rule of TICKET-238 now covers module globals, unresolved locals and untyped closure parameters only (2026-12-15, plan `2026-12-15-local-type-inference`): an unannotated fn/block local `xs := []` keeps open `Ty::Var` slots across statements and errors at its binding line only when its scope ends unresolved. Still open: (Q4) `std := 1` beside `import std.math` is accepted while `math := 1` is rejected; intended? | Rust: `Self` is a keyword; Go `fmt := 1; fmt.Println` and Python `case os: os.path`: the local wins |
| F4 `copy` and the method set | No intrinsic struct `copy`. A type has `copy` only when it declares one, and the author picks shallow or deep. `List.copy` stays shallow. This is not the report's recommendation (a std `Copy` protocol), which also gave enums a `copy`: an enum now gets `copy` only by declaring it, as a struct. Owner 2026-11-14, landed with F4: hook methods are ordinary methods (`(5).str()` is `5`); a built-in never satisfies a user protocol (a user type lists it); a function value compares by identity everywhere, and `Atomic.cas` follows `==`. One method set per type: `Checker::declares_member` + `Checker::intrinsic_method`. | Rust `Clone` is opt-in; CPython `list.copy()` is shallow; Go structural interfaces; CPython/Rust fn identity |
| F5 conversions | `[1].map(Rat.from[int])` (a picked overload as a value) works. Other F5 questions take the report's recommendations unless the owner changes them. | Rust: `<Rat as From<i64>>::from` as a value works |
| F6 range bounds | A missing bound is judged on the value only: `Range.iter` / `Range.len` own the rule, and the checker's literal-only check goes (U7). `(..5).len()` and `r := ..5; r.len()` give the same runtime error. Landed 2026-11-14 with the rest of F6: a malformed `wait` arm head and a non-call `spawn`/`defer` target are parse errors, one text per malformation for both directions and both keywords. | — |
| F7 native tables | No decision needed (latent, no language change). | — |
| F8 numerals | Not decided: `_` in a literal's exponent (`1e1_0`), `json.decode[int]("1.0")`, and whether `1.e5` stays a field access. | CPython/Rust/Go accept `1e1_0`; Go rejects `1.0` into `int` |

## Open findings by rule

These were measured at audit time. Rows that a landed ticket closed (U5 operator against bound, the
iteration-source and range tables of U6/U7) are deleted.

### Builtin types against protocols (U5, U15, U16)

Sibling types that differed with no stated reason:

| Works | Does not | Ancestor |
|---|---|---|
| `"a" + "b"`, `"a" < "b"`, `"b" in "abc"` | `b"a" + b"b"`, `b"a" < b"b"`, `98 in b"abc"` | CPython: all work |
| `"ab".repeat(3)`, `[0].repeat(3)` (2026-11-03: `*` means multiply only, so `[0] * 3` and `"ab" * 3` are both type errors) | — | Rust `str.repeat`, `vec.repeat` |
| `1 == 1.0`, `[1] == [1.0]` | `1 in [1.0]`, `[1.0].contains(1)`, `[1] < [1.5]` | CPython: all `True` |
| tuple of `Hashable` as a map key; a struct or enum with `hash` and `eq` | zero-field struct, enum or struct without both hooks, `int?` | Rust: `Hash + Eq` derive; CPython: enum members and `None` are keys (U15; `T?` owner note 2026-10-21) |
| `false < true` (2026-11-03) | `int? < int?` (`cannot compare int? and int?`, since TICKET-265), `int!str < int!str` | Rust orders both |
| a declared `copy` (landed 2026-11-14, wave 24 F4) | an undeclared struct or enum `copy` | Rust: `Clone` is opt-in on both |
| `iter.take({1, 2}, 1)`, `iter.enumerate({1, 2})` (2026-12-24), `[1.5].sum()` | `{1, 2}.map(f)`, `xs.extend({2})`, `",".join({"a"})` | CPython works |
| `bytearray()`, `bytes()`, `bytearray.zeroed(2)`, `bytes.zeroed(2)`, `bytes.from_iter({1, 2})` (2026-11-03) | — | CPython works |
| `match` literal patterns for int, float (2026-11-03), str, bool, tuple | bytes | CPython `case 1.5:` |

Hook spelling (U16): `remove` returns `V?` on Map, `bool` on Set, nothing on the concurrent
collections. A miss is `None` for `get`/`pop`/`first`, `-1` for `index_of`, a fault for `xs[i]`. `count`
has three meanings. No collection has `clear`.

Derive rules (U15): `for a, b in m` over a `Map[(int, int), str]` gave `(1, 2) x` when the static type
is a Map and `1 2` when the same value is reached through `Iterable[(int, int)]` (DEC-113).

Consistent at audit time: a condition is `bool` for every type (one site). Indexing: the operator and the
bound agree in every cell except the range literal. Ordering: one answer everywhere.

Not in the language for any type, so not a special case: `//`, `**`, unary `+`, `~`, slice assignment,
`del`.

At audit time Deque, Heap, Counter, ConcurrentList/Map/Set, `io.Reader`, a tuple and an enum with `iter`
were not iterable by any consumer.

### Where a construct may appear (U8, U9, U10, U11)

Block and colon expressions by position ("no" is a parse or type error):

| Position | one-line `if` | `match` | `recover` | lambda |
|---|---|---|---|---|
| `x := E`, typed let, `return E`, `yield E` | ok | ok | ok | ok |
| struct field default | ok | ok | ok | ok |
| parameter default | ok | no | no | ok |
| function argument | ok | no | ok | ok |
| list, tuple, map element | ok | no | no | ok |
| `(E)` | ok | no | ok | ok |
| lambda body | ok | ok | ok | ok |
| inline fn body `fn f(): E` | ok | no | ok | ok |
| inline `if c: E` body | no | no | ok | ok |
| interpolation hole | ok | no (`format spec: unknown type char`) | no | no |

Three cells stand out: a field default accepts what a parameter default rejects; a lambda body accepts
`match` and an inline fn body does not; a match-expression arm takes an expression only (Rust arms take
blocks and `return`).

Function kinds:

| Feature | top fn | nested fn | method | lambda | protocol signature | struct ctor | enum variant ctor | native method |
|---|---|---|---|---|---|---|---|---|
| defaults | ok | ok | ok | no | no | ok | no | n/a |
| variadic | ok | ok | ok | no | no | no | no | `print` only; ok as a value |
| named arguments at the call | ok | ok | ok | ok | ok | ok | no | ok |
| own generic parameters | ok | no | ok | no | no | on the type | on the type | ok |
| statement body, `yield` | ok | ok | ok | no | — | — | — | — |
| self-recursion | ok | ok | ok | only when the binding is global | — | — | — | — |
| redefinition | error | allowed, last wins | — | — | — | — | — | — |

(Constructors and type names as values: U10, TICKET-259.)

Destructuring by binding site:

| Form | `:=` | `for` | `match` | fn / lambda parameter | `wait` arm |
|---|---|---|---|---|---|
| flat `a, b` | ok | ok | `(a, b)` | no | no |
| nested `a, (b, c)` | no | no | ok | no | no |
| struct or enum payload | no | no | ok | no | no |
| list `[a, b]`, rest `*r` | no | no | no | no | no |

A bare tuple: `a, b := 1, 2` and `a, b = b, a` work; `x := 1, 2`, `return a, b` ✔, `yield a, b`,
`for x in 1, 2` do not (CPython and Go accept `return a, b`). Since TICKET-273 a 1-tuple is a value `(1,)`, a type
`(int,)` and a pattern (`a, := t`, nested `(b,)`, `match` arm `(a,)`); its type, a match witness and a
box's contents print it `(int,)` / `(false,)` / `Shared((1,))` through one helper, `tuple_text`.
`x := 1,` stays an error (CPython makes a 1-tuple).

`Self` is a keyword (TICKET-300). In a struct or enum method `-> Self`, `Self(1)`, `Self.mk()` and
`Self.A` work; a pattern `Self.A` does not (Rust accepts it).

Boundary blocks: one table, `boundary::RULES` (`checker/boundary.rs`), says what may cross
`spawn`, `defer`, `recover` and a generator body, and every check reads it. Each rejection reads
`'<construct>' is not allowed inside a <block>: <reason>`. An `else` guard crosses every block: the
statement that leaves its block decides. A `break` with no loop at all is `break outside loop`. A
generator body rejects `defer`, `spawn`,
`parallel` and `wait`: a generator opens no nursery (DEC-040).

Top level against a function body: a recursive lambda works as a global and is `unknown name` as a local;
a nested `fn` may be redefined silently and a top-level one may not. The other differences (`?`, `return`,
hoisting, one storage slot per name) are documented.

### Parser and lexer (U1, U8, U12, U14, U17, U18)

Rows (S1-1, S1-2, S2-8 and S2-1 went to TICKET-249, 250 and 252):

| ID | Sev | Finding | Chezzi | Ancestor | Status |
|---|---|---|---|---|---|
| S1-5, S2-2 ✔ | P2 | a line break between operands inside a hole | `unexpected end of line in expression` | CPython `6` | fixed (re-run 2026-11-08, release `5dc9f69c`: `print("{x +⏎ y}")` prints `6`) |
| S1-3 ✔ | P1 | CRLF file with a blank line inside a block | `unexpected indented block in expression` | CPython runs | fixed by TICKET-271 |
| S1-4 ✔ | P2 | CRLF inside a string literal keeps `\r` | `"a⏎b".len()` is `4` | CPython `3` | fixed by TICKET-271 |
| S2-3 ✔ | P2 | postfix `?` lost to maximal munch: `oo(x)??`, `o(x)?..5` | parse error; `oo(x)?? - 1` parses as coalesce | Rust runs both | fixed by TICKET-272 (2026-10-20): `Lexer::question` reads a `?` run by its spacing |
| S2-4 ✔ | P2 | `return a / b, a % b` | `expected end of line, found ','` | CPython, Go `3 1` | fixed (re-run 2026-11-08, release `5dc9f69c`: prints `3 1`) |
| S2-7 | P3 | 1-tuple type and pattern | parse error; renders `(int)` | Rust `(i64,)` | fixed by TICKET-273 (one comma-list reader, `comma_tail`; one tuple writer, `tuple_tail`) |
| S3-1 ✔ | P1 | check and run are exponential in a `recv.name[X](args)` chain: `.map[int](inc)` repeated | 12 links 224 ms, 16 links 3.5 s, 18 links over 10 s; without `[int]` 30 links take 8 ms | rustc: 30 links in 81 ms | fixed by TICKET-269 (debug `chezzi check`, 16 links: 7243 ms -> 27 ms) |
| S3-3 ✔ | P2 | `t.0[i](5)` on a tuple whose element 0 is a list of functions | `unknown type 'i'` (read as a type argument); `t.0[0](5)` works | Rust, CPython `4` | fixed (re-run 2026-11-08, release `5dc9f69c`: `t.0[i](5)` prints `4`) |
| S3-4 ✔ | P2 | the generator ban on `spawn`/`defer`/`parallel`/`wait` is bypassed inside a `recover` block in an `assert`; same gap gives a false "`yield` can only appear inside a generator" | check OK; the task outlives the generator | the checker's own rule | latent: no program reaches it (a block-form `recover` sits only after `:=`, `=`, `return`); the copy is deleted, `ast::stmt_blocks` is the one walk (2026-11-08, `tests/stmt_blocks_grid.rs`) |
| S3-6 | P3 | grammar and parser drift that the conformance test cannot see: `(x) := 5`, `enum E { A() }`, `where T: None` | parser and `docs/reference/grammar.bnf` disagree on accept/reject | — | not filed; the negative literal in a sub-pattern (`(-1.5, -2):`) is in the grammar since 2026-11-03 |

Facts with several deciders (from the grammar hunter's table):

| Fact | Deciders at audit time | Rule that removes it |
|---|---|---|
| what `head[X]` means (index or type argument) | three parser copies of the "headed" test (the first lacks the tuple-index exclusion); the checker infers a value receiver once per link (TICKET-269) | one `bracket_head` function; the checker decides from the receiver type it already has (S3-1, S3-3) |
| what a statement contains | one owner, `stmt_blocks` (`src/ast/mod.rs`), one exhaustive match over every statement kind; the yield scan (`parser/stmt.rs`) and the generator rules (`checker/fn_body.rs`) read it (2026-11-08) | done (S3-4) |
| a fused two-character token that means two operators | one decider, `Lexer::question` (`lexer/mod.rs`); the three parser splits are deleted (TICKET-272). `!=` after a type is still split in the parser (`bang_eq`) | split it in one place (S2-3) |
| the shape of a tuple, a negative literal, a bound head | a tuple: one reader, `comma_tail` (`parser/cursor.rs`), for the value, type, pattern and target lists, and one writer, `tuple_tail` (`base/words.rs`) (TICKET-273); a negative literal and a bound head: separate code in expression, type and pattern position | one helper per form, parameterised by the element parser (S3-6) |
| the grammar is the specification | `cargo test conformance` compares accept/reject on a corpus; it never compares the tree and never checks that a parser-accepted program is derived by the grammar | a mutation differential in the suite (a working model ran about 146,000 mutants with no parser crash) |

Clean: the expression parser (3,000-expression parenthesisation differential, 0 differences); statements
never join across lines; dangling `else`/`elif` matched CPython on about 4,300 generated programs; bracket
line joining; every pattern form; numeric literal edges; all 143 code blocks of the syntax reference.

### Names (U13)

| Finding | Detail |
|---|---|
| a user type named like a builtin function is accepted and its constructor is dead | `struct print { x: int }` checks clean; `print(1)` still prints. `enum chr { A }` then `chr(65)` prints `A`. But `print := 3` shadows, `fn print` is rejected, `struct range` is rejected. Order at audit time: variable > builtin > user type |
| divergence is decided by name | only `panic` is bottom-typed; `os.exit` and a user `fn die(msg: str): panic(msg)` are ordinary calls (TICKET-263, Go `os.Exit`), so a caller "can fall off the end" and the error says to write `panic(...)` after a user or module call. No `never` type |
| `Error.origin()` | an ordinary bodied default inherited by a type that LISTS `Error`; its body calls the private `_origin_of` seam, so the runtime still owns the stamp. A data field named `origin` is a field (`d.origin`) and does not take the default's slot (`d.origin()` still reaches it); a method of the name, any signature, is ordinary; a fn-typed field of the name shadows the default. The runtime's rule is the method table's `FieldOr` entry: a call of a field's name invokes the stored value when it is callable, else the entry the name had before the field (a method, a default, an intrinsic); `StructDef::fn_fields` marks a definitely-fn field, which needs no fallback |
| `Sized.is_empty` / `Eq.ne` | std protocol defaults (`self.len() == 0` / `not self.eq(other)`): a listing type inherits one, a same-signature written method wins, and neither is a hook (`!=` negates `eq`). A default is declared in its protocol's module, so a direct call needs that module imported; `Heap`/`Deque` inherit `is_empty` from `Sized`. An unspelled std default is tree-shaken (`ModuleGraph::spelled_members`) |

Builtins the language itself cannot express: `List()`/`Set()`/`Map()` (an internal union, not
`Iterable[T]`); `Channel`, `Shared`, `RwShared`, `Atomic`, `Executor` (dedicated
opcodes and type variants); `json.decode[T]`; the signatures of `Shared.read` and `Executor.submit`
(attached in Rust).

## Why this keeps happening

Most P0 and P1 findings of waves 16 to 23 have one cause: a feature was added and one of the sites that
decide a fact about it was not updated, with the build and tests green. Examples: TICKET-247 (a wildcard
arm absorbed `?x`), TICKET-248 (one of five readers saw the raw type variable), TICKET-250 (12 of 13
runtime hook calls skipped the generator path; four sites tested the spelling `self`), TICKET-249 (14
parser sites decide "does the next line continue", two with a different test).

The tests missed them because:

- the test is written from the same list as the fix, so a missed site is missed twice;
- the compiler is type-blind, so the checker accepts and the run time does something else;
- a Rust `_ =>` arm gives a new enum variant the old behaviour;
- earlier fixes were point patches (34 of 51 in TICKET-120..176).

### Gates that make a missed site a failure

| # | Gate | Catches | Does not catch | Status |
|---|---|---|---|---|
| G1 | the wildcard-arm lint is an error for enums in the library and binaries | a new variant with no decision at a site | a hand list of builtin types that is not an enum match | built (TICKET-251, [`lessons.md`](lessons.md) §4) |
| G2 | family grid tests loop over the enum's variants, not over a written list | a new variant with no test row | — | not built |
| G3 | an agreement test generated for every type × operator: the operator accepts exactly when the bound accepts | `in`/`Contains`, `+`/`Add`, half-hook types | disagreement outside protocols | not built |
| G4 | count gates: the number of name-string tests of user-facing names (509 at audit) and of "mirrors" / "keep in sync" comments may only fall | new by-name dispatch | existing sites | not built |
| G5 | a tree differential for the grammar: token-mutated programs, grammar derivation against parser tree | "both accept, different tree" | — | not built |

Gates stop new disagreement. The unifying rules above repair what exists.

### Structural changes that remove the mechanism

| Change | Removes |
|---|---|
| builtin types declare their protocols in `std/*.chz` like user types, and every operator asks the one conformance decider | most of the 888 builtin-type arms; every operator-against-bound disagreement |
| one method table per type; the run time dispatches from the table, not from name strings | the 226 name tests in `src/vm`. The method-call half landed 2026-11-15: a call carries a method id and `Vm::do_method_call` reads one entry of `Program::methods` (`base/method_table.rs`), so its 13 name-keyed deciders are gone |
| no wildcard arm on a language enum (G1) | the "new construct silently absorbed" class |
| a builtin type's constructor only makes an empty value; `T.from_iter(xs)` / `T.zeroed(n)` are static `native fn` decls of its prelude `native struct` (2026-11-03) | the checker's and the VM's per-type constructor-with-argument arms, the hand list of prelude type names in `hoist.rs` / `graph_pass.rs`, and `infer_conv_arg` |
| a scalar's constructor gives its zero value (`int()` is `0`); a conversion is a `native fn` method of the source type's prelude `native struct` (`n.to_float()`, `f.to_int()`), and display is `"{x}"` (2026-11-03) | the cast arms with an argument (`builtin_int`/`float`/`bool`/`str` in the VM), the cast domain list `reject_non_scalar_cast`, and the scalar receivers' separate "no method" arm |

Do these before the JIT: a JIT adds one more copy of each by-name dispatch.

### The agent pipeline

The pipeline amplifies the shape of the ticket: a symptom ticket produces a point patch, a family ticket
produces a structural fix (TICKET-247 to 250 each named a single source and landed a grid of 400 to
3,800 cells). A prompt tells; a gate enforces. Pipeline-side fixes proposed:

| Fix | Kind |
|---|---|
| review and plan-validation stages may run the `chezzi` binary under `timeout` | stage allow-list plus one prompt line |
| triage answers "which other sites decide this fact", by grep, before planning | prompt; stronger with a gate |
| a post-merge neighbour probe on the release binary (same shape, other token, type, position) | a new stage |
| the family test is written by a stage that has not seen the fix | a new stage and stage order |

Owner direction (2026-10-11): fixes are done outside the pipeline for now.

## Documented as deliberate (class A), for the owner to reconfirm

- A tuple is not iterable, indexable or sized; only `.N` and destructuring.
- `float` is not Hashable. A Map iterates its `(k, v)` pairs, so `Map.from_iter(m)` copies `m`.
- Int `/` truncates and `%` follows the dividend (`-7 / 2` is `-3`; CPython `-4`).
- A present `T?` prints as its bare payload.
- Types, `import`, `test fn`, `extern`, `native` are top-level only (owner decision).
- Reversed 2026-11-14 (wave 24 F4): an intrinsic hook method is an ordinary method, `(5).str()` is
  `5`, and a same-shaped user protocol (`protocol MyStr { fn str(self) -> str }`) accepts `int`, a
  handle included, through its intrinsic method.
- Protocol conformance includes parameter names (TICKET-187; Go accepts any names).
- `defer` is block-scoped (Go: function-scoped).
- Return type is inferred only for an inline-expression body.
- `recover` and `match` are not allowed inside brackets because layout is off there.

Several of these are the documented half of a rule in the table above (U5, U8). Documenting a special
case does not make it consistent.

## Doc drift found on the way

Items fixed since the audit are dropped (the generator annotation, `range()` in the syntax reference).

- `docs/reference/grammar.bnf` (the Concurrency comment) says the parser and checker enforce "spawn only
  inside a `parallel`".
- The syntax reference says `iter()` on an `Iterator` returns itself; on a struct with only `next`, the
  `iter` method does not exist.
- False diagnostics: "named arguments are only supported on
  functions, struct constructors, and struct methods"; every parse error is labelled "resolve error"; `t := (1, None)`
  suggests `(int, int?)`.
