## 8. Enums & pattern matching

```chezzi
enum Shape {
    Circle(int)         # a variant with data
    Square(int)
    Point               # a variant without data
}

fn area(s: Shape) -> float {
    match s {                          # must cover every variant
        Shape.Circle(r) { return 3.14 * (r * r).into[float]() }
        Shape.Square(n) { return (n * n).into[float]() }
        Shape.Point { return 0.0 }
    }
}
```

Write one variant per line. `A B` on one line is `expected newline after enum variant 'A', found identifier 'B'`.

**A variant is always `Enum.Variant`**: as a value (`Shape.Point`), a constructor (`Shape.Circle(2)`) and a pattern. So two
enums may share a variant name.

- A bare name is an error, `'Point' is a variant of enum 'Shape'; write it qualified as 'Shape.Point'`, unless the file
  [imports the variant](14-imports.md#variant-import).
- `?x`, `!e` and `None` stay bare.
- A local or a parameter with the name of the enum shadows the enum.

After `import geo`, write `geo.Color.Red`, as a value and as a pattern:

```chezzi fragment
import geo as g

match shp {
    g.Shape.Circle(r): r * r
    g.Shape.Point:     0
}
```

The prefix is the module name, its `as` alias, or the full path after an import with no alias (`lib.geo.Color.Red`). The
module must own the enum. `geo.Red`, without the enum name, is an error.

**Generic enums** take type parameters as structs do, also with bounds (`[T: Comparable]`) and several of them
(`Either[A, B]`). Inside the enum, `Self` or `Tree[T]` names its own type:

```chezzi
enum Tree[T] {
    Leaf
    Node(T, Self, Self)
}

fn sum(t: Tree[int]) -> int {
    match t {
        Tree.Leaf { return 0 }
        Tree.Node(v, l, r) { return sum(l) + v + sum(r) }   # v is an int
    }
}

print(sum(Tree.Node(1, Tree.Leaf, Tree.Leaf)))      # T comes from the arguments
e := Tree[int].Leaf                                 # nothing to infer T from: write it
```

Type arguments stand on the enum, not on the variant (§7b): `Tree[int].Node(..)`, `Pair[int, str].Both(1, "a")`, and for a
static method `Box[int].empty()`. `Tree.Node[int](..)` is `put the type arguments on the type: Tree[int].Node(...)`. An
annotation works too. At run time a `Tree[int]` and a `Tree[str]` have the same shape.

**Methods** stand after all variants. `self` is the whole value, and a method may use the type parameters of the enum:

```chezzi
enum Light {
    Red
    Green
    fn next(self) -> Light {
        match self {
            Light.Red { return Light.Green }
            Light.Green { return Light.Red }
        }
    }
}

print(Light.Red.next())      # Green
```

**Protocols.** An enum satisfies a protocol only if it lists it, as a struct does (§7): `enum Col(Stringable)`,
`enum Tree[T](Shape)`. It must write every method with the signature of the protocol, and satisfy the parents of the
protocol. `Eq`, `Stringable`, `Hashable` and `Comparable` need no method: the enum gets it from its variants and payloads.

- Printing needs nothing. `==` needs `Eq`: `enum Col(Eq)`. A `fn str(self) -> str` changes the printing when the enum lists
  `Stringable`. `match` and `x == None` need no `Eq`.
- List `Hashable` for a map key or a set element and `Comparable` for `<`: `enum Size(Hashable, Comparable) { S  M  L }` has
  `Size.S < Size.L`. The order is the order of the variants, then of the payloads.
- List `Add`, `Sub`, `Mul`, `Div`, `Mod`, `Neg` and write the method for an operator. The enum then also fits a bound such as
  `[T: Add]`.

### Patterns

| Pattern | Matches | Binds |
|---|---|---|
| `?v` | a present `T?`, a successful `T!E` | `v` |
| `!e` | the error of a `T!E` | `e` |
| `None` | an absent `T?` | |
| `?(?v)`, `?None` | a nested `T??`, layer by layer | `v` |
| `?(a, b)` | a present tuple | `a`, `b` |
| `!IoErr(code)` | the error of a `T!IoErr`, where `IoErr` is a struct | `code` |
| `Color.Red`, `Shape.Circle(r)` | that variant | `r` |
| `Point(x, y)` | that struct | `x`, `y` |
| `3`, `-3`, `1.5`, `"a"`, `true` | that literal | |
| `1..5`, `1..=5` | an `int` in the range, without or with the end | |
| `(x, 0)` | that tuple shape | `x` |
| `name` | anything | the whole value |
| `_` | anything | |

- Patterns nest: a payload, a tuple element or a struct field takes any pattern.
- `!IoErr(code)` needs the declared error type to be `IoErr`. On a `T!` it is
  `variant pattern 'IoErr' cannot match a value of type Error`.

**What closes a match.** Every value must be covered.

| Value | Closed by |
|---|---|
| an enum | every variant |
| `T?` | `?v` and `None` |
| `T!E` | `?v` and `!e` |
| `bool` | `true` and `false`, also as `true \| false` |
| a tuple | `(x, y)`, or arms that cover every combination of its elements: `(true, _)`, `(false, true)`, `(false, false)` |
| a struct | `Point(x, y)`, or arms that cover every combination of its fields: `S(true, _)`, `S(false, _)` |
| `int`, `float`, `str` | only `_` or a name |

- `_` or a bare name closes every match.
- An arm with a guard closes nothing. A payload is covered like a tuple: `?v` closes `?`, and so do `?true` and `?false`
  together for a `bool?`. `?0` or `Pair(0, y)` alone does not.
- A missing case is an error that shows the pattern: ``pattern `?_` is not covered``, ``pattern `!_` is not covered``,
  ``pattern `E.B(_)` is not covered``, or ``add a `_` arm``.
- The first arm that matches runs. A repeated arm is an error, `duplicate match arm '?_'`, also for a literal (`1` twice,
  `1 | 1`, `0.0` and `-0.0`). An arm with a guard may come before the same arm without one: `1 if c:`, then `1:`. A range
  inside an earlier range is not reported.
- An arm that can never run is a warning, and the exit code does not change:
  `unreachable match arm: an earlier arm already matches every value`.

**A bare name always binds.** So a constant is rejected as a pattern; compare it in a guard:

```chezzi fragment
LIMIT: const int = 3
match n {
    x if x == LIMIT: print("at the limit")
    other: print(other)
}
```

`LIMIT:` is `` `LIMIT` is a constant; to compare write `x if x == LIMIT`, to bind use a new name ``. A variant name, `None`
too, never binds.

**Guards.** `pattern if cond:` runs when the pattern matches and `cond`, which sees the bound names, is true. Otherwise the
next arm is tried.

**Or-patterns.** `p1 | p2` matches when one side does, also inside another pattern: `(1 | 2, x)`, `?(1 | 2)`. Every side must
bind the same names with the same types.

```chezzi fragment
match shape {
    Shape.Circle(a) | Shape.Square(a): a
    Shape.Point: 0
}
```

**Literals and ranges.**

- A `float` pattern compares by `==`: `-0.0` matches `0.0`. There is no pattern for NaN.
- A range takes `int` bounds, and they may be negative: `-10..-5`. Both bounds must be written. A `float` bound is a parse
  error: `a range pattern takes integer bounds, found float 1.5`.
- A range that can hold nothing is an error in every position (`5..1`, `3..3`, `5..=3`): `empty range pattern '5..1': …`.
- In a string pattern `{{` and `}}` are braces, as in a string: `"{{x}}"` matches `{x}`. A hole with only digits is text:
  `"{4}"` matches `{4}`. A real hole `"{x}"` is an error, `a string pattern cannot interpolate: …`; compare in a guard. A raw
  `r"{x}"` keeps its braces.

**Struct patterns** bind the fields by position, in the order of the declaration:

```chezzi
struct Point {
    x: int
    y: int
}

match Point(0, 2) {
    Point(0, 0): print("origin")
    Point(0, y): print("on the y axis")
    rest:        print("at {rest.x},{rest.y}")
}
```

- They nest (`Line(Point(x, y), _)`) and work on a generic struct: `Box(v)` on a `Box[int]` binds an `int`.
- After `import geo`, write `geo.Point(x, y)`.
- Only your own structs work, not a struct of the standard library such as `regex.Match`.
- These are errors: another struct's name, a wrong number of fields (`struct 'Point' binds 2 field(s), but 1 given`), a
  prefix that is no module (`E.Point`), and an arm that repeats an earlier one
  (`Point(x, y)`, then `Point(a, b)`).
- They exist only in `match`: not in `Point(x, y) := p`, and not as a parameter. A group `(x)` of one name is that name at
  `:=`, in a `for`, in a comprehension and in a `wait` arm.

**The type must be known.** `fn(x): match x { E.A: …; E.B: … }` gets the type of `x` [from its
context](03-operators-and-functions.md#what-the-compiler-infers). When nothing gives it, a variant or a tuple pattern is an
error, also with a `_` arm: `cannot match a variant pattern on a value of un-inferable type; annotate it`. Write
`fn(x: (E, int)): …`. Literals, ranges, `_` and names work there, but all literals must have one type.

### `match` and `if` as expressions

```chezzi fragment
label := match shape {           # one value for each arm, each arm on its own line
    Shape.Circle(r): "round"
    Shape.Square(n): "boxy"
    Shape.Point:     "dot"
}

sign := if n > 0: "pos" else: "neg"                        # `else` is required
grade := if s >= 90: "A" elif s >= 80: "B" else: "F"
if n > 0: print("pos") else: print("neg")                  # as a statement: the value is dropped
```

**The one-line `if … else`** has one expression in each branch.

- A statement there (`if c: return 1 else: return 2`, `if c: x = 1 else: x = 2`) is a parse error. Write
  `if c { return 1 } else { return 2 }`.
- An `if` with blocks gives no value: `x := if c { 1 } else { 2 }` is an error. A block never has a value; only an expression
  body such as `fn a(): 1` returns by itself (§5).
- As a statement its branches may have different types: `if c: print(1) else: xs.len()`. A branch that calls a function with
  a `T?` or `T!E` result gets the [dropped-value warning](10-errors.md#a-dropped-value-warns).

**All branches and arms must have one type** where the value is used. Nothing is converted or wrapped to make them agree
([join](02-variables-and-types.md#built-in-types)).

| Code | Gives |
|---|---|
| `x := if c: 1 else: 2.5` | `branches have incompatible types: int and float — write 1.0 (or x.into[float]())` |
| `x: float = if c: 1 else: 2` | an error too: write `1.0` |
| `x := if c: Sq(2) else: Tr(9)` | `branches have incompatible types: Sq and Tr` |
| `x: Sh = if c: Sq(2) else: Tr(9)` | ok: both fit the protocol `Sh`. An argument or a declared return type works the same |
| `x: int? = if c: n else: None` | an error, also as an argument: write `?n` |
| `x := if c: ?1 else: ?2` | an `int?` |
| `x: int!DbErr = if c: !DbErr(1) else: ?1` | the annotation types every branch |

Two `int!str` branches give an `int!str`; the error type is never changed.

**Where a `match` value or a `recover { … }` may stand.** It must be the whole value:

| Allowed | An error: bind it first, `v := match n { … }` |
|---|---|
| after `:=` and `=`, also typed or with several targets | an argument, a list, tuple or map element, `(…)`, a hole in a string |
| after `return` and `yield` | an operand: `1 + match …`, `x ?? match …` |
| after a `:` that takes one expression: an inline `fn` or closure body, a `match` or `wait` arm, `if c: match …` | a branch of the one-line `if … else` |
| as the default of a parameter or a field | after `+=`, and in an `assert` |
| at the start of a line, as a statement | |

`if a: b else: c`, `recover: expr` and a closure may stand anywhere.

**Line ends.**

- The statement ends at the `}` of the block. Only an [`else` guard](10-errors.md#else-handle-and-leave) may follow, on the
  same line or the next: `x := match n { … } else e { … }`.
- An `else` or `elif` on the next line belongs to a statement `if` or `elif`, or to a `wait` arm. After a `for`, a `while` or a
  `match` arm it is an error. An `if` that gives a value keeps its `else` on its own line.
