# Special cases: the unifying rules and the owner's decisions

The owner's rule: the language stays consistent. A special case is a place where one construct, type or name gets its
own rule instead of the general one. Each one is a future bug: the next feature is added beside it, and the two rules
drift apart.

This page has the rules that remove the special cases, and what the owner decided. The audit behind it (2026-10-11,
about 4,000 programs) is in git: `git log -- docs/contributing/special-cases.md`. What still fails is in
[`backlog.md`](backlog.md) "Open bugs".

## The pattern

> A capability ("can this be iterated", "can this be added", "is this the receiver", "does the next line continue this
> expression") is decided by a hand-written list in each place that needs it. The lists were written at different times
> and name different members.

## Unifying rules

All of them are built, except what the last column names. An open case has its line in `backlog.md`.

| # | Rule | Open |
|---|---|---|
| U1 | The `}` ends a block expression. An `else` belongs to the header or value whose `}` stands before it, on the same line or the next. On the next line it never belongs to a `:` body. | |
| U2 | A hook is the method that satisfies the builtin protocol. A declared type with methods is one kind: struct and enum alike. | |
| U3 | A receiver is the first parameter of a method, named `self`, and nothing else. | |
| U4 | An un-hinted `?x` is a carrier from its creation. A wrapper holds its operand. | |
| U5 | An operator accepts a type exactly when the type satisfies the operator's protocol. Builtin types declare their protocols like user types. | `<` on `T?`, `T!E` and mixed lists |
| U6 | One iteration source: `for`, comprehensions, `T.from_iter`, destructuring and `Iterable` ask one function. | list methods that take only a `List`; the concurrent collections |
| U7 | A range is a value. | |
| U8 | A block expression is legal in value position only, by one list for every construct. | |
| U9 | One pattern grammar at every binding site. A bare tuple is a tuple wherever an expression list ends a statement. | a `Self.A` pattern; a `bytes` pattern |
| U10 | A function is a function: one parameter-list grammar and one "is a value" rule for every callable. | defaults, variadics, generics and names by function kind |
| U11 | A boundary block (`spawn`, `defer`, `recover`, a generator body) states once what may cross it: `boundary::RULES` (`checker/boundary.rs`), one message shape. An `else` guard is no boundary: the statement that leaves its block decides. | |
| U12 | The string/hole seam has one owner: the hole scanner sees what was written, not what the escapes produced. | |
| U13 | One name-resolution rule and one reserved set. A declaration shadows a builtin. A function that never returns is declared `-> never`. | a nested `fn` declared twice; `std := 1` beside an import of a std module |
| U14 | A physical line has one definition: CRLF ends a line as LF does, and a line of only spaces, tabs or a comment is blank. | |
| U15 | Derive rules are stated once: hashing, compound assignment, `for a, b in m` by static type. | |
| U16 | Collection methods follow one convention. | `remove`, `clear` |
| U17 | `head[X]` has one reading, decided once. | |
| U18 | Syntax-tree walkers are exhaustive: no wildcard arm. | |

## Owner decisions

### Operators, iteration, collections (U5, U6, U15, U16)

- `a in b` requires `b: Contains[A]`; `for a in b` requires `b: Iterable[A]`. A builtin declares a protocol with a
  condition where it needs one (`List[T]: Contains[T] where T: Eq`).
- `bytes` gets what `str` has: `+`, `<`, `in`. `*` means multiply only; repeat is `.repeat(n)`.
- An operator returns a new value and never changes an operand, for every builtin and std type. `x OP= v` means
  `x = x OP v`, so `xs += [v]` builds a new list. Change in place with a method: `xs.push(v)`, `xs.extend(ys)`. A user
  type can break the rule; the docs state it as a convention.
- One name per job across collections. Membership is `contains`. `reversed()` returns a new value on `List`, `str`,
  `bytes` and `bytearray`; `reverse()` changes in place and exists on `List` and `bytearray` only.
- A miss is `None` for `get`, `pop` and `first`, `-1` for `index_of`, and a fault for `xs[i]`.
- `Channel[T]` satisfies `Iterable[T]`. `for v in ch` ends when the channel is closed and empty, and `List.from_iter(ch)`
  blocks until then.

### Ranges and slices (U7)

- `a..b` and `a..=b` (inclusive) build a `Range` with the fields `start: int?`, `end: int?`, `step: int = 1`,
  `inclusive: bool = false`. The literal and the constructor build the same value: `(0..3).by(2) == Range(?0, ?3, 2)`.
  Every rule is about the value, not the spelling.
- `Range` is `Iterable[int]`, `Contains[int]`, `Eq` and `Hashable`. It is not an `Iterator`: one range can be iterated
  twice. It has no `r[i]`.
- The literal has no step; `.by(step)` sets one. There is no `range()`; a list is `List.from_iter(0..n)`.
- `..` binds below arithmetic and above comparison and `in`.
- "Inclusive" includes the end value in each step direction: `(2..=0).by(-1)` gives `2, 1, 0`.
- `for i in 5..` is lazy and legal, and faults with integer overflow at the top of `int`. A collector does not test for an
  open range: `List.from_iter(5..)` runs until memory ends, as in Rust.
- `.len()` on a range with a missing bound faults, and a range with no start cannot be iterated. `Range.len` and
  `Range.iter` own these rules; the checker has no copy for literals.
- `xs[a..b]` slices through `Slice`: `slice(self, r: Range)`. A slice selects the positions the range yields, so a stepped
  range obeys its step. Open ends work in a slice and with `in`. A reversed copy is `xs.reversed()`.
- A negative bound counts from the end, in every slice form (CPython; Rust has none). One function resolves a range
  against a length `n`: a missing start is 0 and a missing end is `n`; a negative `b` becomes `b + n`; an inclusive end
  then adds 1; both bounds clamp to `0..n`; start >= end gives an empty result. So `xs[0..=-1]` is the whole list.
- A plain index stays strict: `xs[-4]` faults.
- A type that declares both `slice(self, r: Range)` and `index(self, k: Range)` is a declaration error, because `x[r]`
  would be ambiguous. A `Map` with range keys has no `slice`, so `m[0..3]` is a key lookup.
- `g[0..2].push([9])` changes a temporary copy: one warning, at top level and in a spawned function alike. `s.get().push(2)`
  has no warning, because `get()` returns the box's live value.
- A general memory fault (CPython's `MemoryError`) is a possible later feature, not planned.

### Blocks, tuples, functions, names (U8, U9, U10, U13)

- A block expression is legal at the right side of `:=`, `=`, `return` and `yield`, and as the one expression after a `:`
  (an `if` or `fn` body, a lambda, an arm). Layout is off inside brackets, so a `match` or a `recover` block is not legal
  there.
- The `if` form is an expression only on one line (`if a: b else: c`, with `elif`). An `if` with a `{ }` block is a
  statement, because a block has no tail value. A `match` used as a value has expression arms.
- `recover { … }` has the type `!` (`()!`), with the success value `()`. `recover: expr` has the type `T!`. To take a value
  out of a block, assign inside it. Docs and errors write `!` for this type.
- One unpacking grammar at `:=`, `for`, comprehensions and `match`. No outer parentheses (`a, b := t`); a nested pattern
  takes them (`a, (b, c) := t`); `_` skips a slot; a bare tuple is a tuple at the end of a statement (`return a, b`).
- Outside `match`, only a shape whose size the checker knows unpacks: a tuple or struct fields. There is no list unpack
  and no `*rest`. An enum variant unpacks in `match` only.
- `x := 1,` stays an error (CPython makes a 1-tuple); write `(1,)`.
- A type name is never a value: `xs.map(MyStruct)`, `xs.map(E.Variant)` and `xs.map(str)` are errors that say so. Write
  `fn(e): MyStruct(e)`. A picked overload is a value: `[1].map(Rat.from[int])`.
- `Self` is a keyword. In a method, `Self(...)` and `Self.m()` are values.
- Every binder hides a full module path: a `match` capture, an `else` error name and a nested `fn` too.
- An unannotated `xs := []` in a function or block keeps its open type across statements, and is an error at its line
  only when its scope ends with no type found. A module global, an unresolved local and an untyped closure parameter
  are not inferred that way.
- The same quote is legal inside a hole; a backslash in hole code is an error; the first `:` outside brackets starts the
  format spec. An `extern` library name takes no hole.

### `copy` and the method set

- A type has `copy` only when it declares one, and its author picks shallow or deep. `List.copy` is shallow. There is no
  std `Copy` protocol.
- A type has one method set: `Checker::declares_member` plus `Checker::intrinsic_method`. A hook method is an ordinary
  method: `(5).str()` is `5`.
- A builtin never satisfies a user protocol; a user type lists the protocol.
- A function value compares by identity everywhere, and `Atomic.cas` follows `==`.

### Concurrency

- A run deadlocks only when every task is blocked. The one global check reports it and lists every task at its wait, also
  one that waits at a join. It is always fatal; no `recover` catches it. A lock cycle and a task that re-enters its own
  guard are reported by that check, not by a fault of their own. A partial deadlock hangs, as in Go.
- `CUT` marks only a guard held by a task that `chezzi test` dropped at a deadlock. A cancel of a holder releases its guard
  while it unwinds and publishes its partial change, as Go's `defer mu.Unlock()` does.
- On every exit of a `parallel` block but fall-through, its own `defer`s run before its tasks are cancelled and joined,
  wherever the `recover` is. On fall-through they run after the join.

### Deliberate, for the owner to look at again

- A tuple is not iterable, indexable or sized: only `.N` and destructuring.
- `float` is not `Hashable`. A `Map` iterates its `(k, v)` pairs.
- An enum has no derived `hash`, and a `T?` is not a map key.
- Int `/` truncates and `%` follows the dividend: `-7 / 2` is `-3` (CPython: `-4`).
- A present `T?` prints as its bare payload.
- Types, `import`, `extern` and `native` are top-level only.
- A method that satisfies a protocol must also have its parameter names (Go accepts any).
- `defer` is block-scoped (Go: function-scoped).
- A return type is inferred only for an inline-expression body.
- A local lambda cannot call itself by its name: use `fn`.
- Not in the language for any type: `//`, `**`, unary `+`, `~`, slice assignment, `del`.

## Why this keeps happening

Most P0 and P1 findings of bug-hunt waves 16 to 23 have one cause: a feature was added, one of the sites that decide a
fact about it was not updated, and the build and the tests stayed green. Examples: a wildcard arm absorbed `?x`; one of
five readers saw the raw type variable; 12 of 13 runtime hook calls skipped the generator path; 2 of 14 parser sites had
their own test for "does the next line continue".

The tests missed them because:

- the test is written from the same list as the fix, so a missed site is missed twice;
- the compiler is type-blind, so the checker accepts and the run time does something else;
- a Rust `_ =>` arm gives a new enum variant the old behaviour;
- earlier fixes were point patches (34 of 51).

So a fix does this:

- One table or one function decides the fact, and every site asks it. Builtin types declare their protocols in
  `std/*.chz`, every operator asks the one conformance decider, and the run time dispatches from
  `Program::methods` (`base/method_table.rs`), not from name strings.
- No wildcard arm on a language enum. The lint is an error in library and binary code ([`lessons.md`](lessons.md) §4).
- A grid test loops over the enum's variants or a generated type × operator table, not over a written list.
- The ticket names the family, not the symptom. A symptom ticket gives a point patch.

Gates not built: [`backlog.md`](backlog.md#tests-and-oracles).
