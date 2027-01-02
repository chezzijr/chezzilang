## Standard library

`chezzi docs std` prints the list of modules, and `chezzi docs std.<module>` prints one module. Without an import you have
`print`, `panic`, `ord`, `chr`, `Range`, the containers, `Channel`, and the methods of the built-in types (`s.upper()`,
`xs.push(1)`, `m.get(k)`): `chezzi docs std.prelude`.

## Numeric semantics

### Integers

`int` is 64 bits, signed. An overflow never wraps: it is a fault that `recover` catches, `integer overflow in <op>`.

| Operation | Gives |
|---|---|
| `+ - * /`, negation, `MIN / -1`, `math.abs(MIN)`, `xs.sum()` of `int`s, a `<<` that loses a significant bit | overflow is a fault |
| `/` and `%` by zero, a shift by an amount outside `0..64` | fault |
| `MIN % -1` | `0` |
| `/` | rounds toward zero: `-7 / 2` is `-3` |
| `%` | has the sign of the left side: `-7 % 3` is `-1` (Python gives `2`) |

- **A constant expression that always faults is a type error** with the run-time text: `9223372036854775807 + 1`, `1 / 0`,
  `1 << 64`. For an `int` left side, a constant zero divisor or a constant shift amount outside `0..64` is enough: `x / 0`,
  `x % 0`, `x << 64`, `x >> -1`, and `x /= 0`, `x <<= 64`.
- A generic `T: Div` and a type with a `div` hook divide only by their own type, so `x / 0` is `cannot apply / to T and int`.
- **`checked_add`, `checked_sub`, `checked_mul`, `checked_div`, `checked_rem`, `checked_shl`, `checked_shr` and `checked_neg`
  give an `int?`**: the value of the operator, or `None` where the operator faults: `1.checked_div(0)`, `1.checked_shl(64)`.

### Floats

A `float` is IEEE-754 and an operation on it never faults: `1.0 / 0.0` is `inf`, `-1.0 / 0.0` is `-inf`, `0.0 / 0.0`,
`5.0 % 0.0` and `math.sqrt(-1.0)` are `NaN`. `1.5 / 0` is legal too. Test with `math.is_nan`, `math.is_inf`,
`math.is_finite`. `try_into[int]()` of these values is an error.

- **`%` has the sign of the left side**, as for `int`: `-7.0 % 3.0` is `-1.0`, `7.0 % -3.0` is `1.0`. Python's sign follows
  the right side, and its zero divisor raises.
- **The operators follow IEEE:** `<`, `<=`, `>`, `>=` and `==` with a `NaN` are `false`, `!=` is `true`.
- **A container finds an element that is the same value or equal** (Python's rule). With `xs := [n]` for a `NaN` `n`,
  `[n] == [n]` and `n in xs` are `true`, and `index_of` and `unique` find it. A `NaN` from another computation stays unequal.
- **Sorting uses one total order:** `sort()`, `sort_by_key`, `min()`, `max()` and `a.compare(b)` put `NaN` at one end and
  treat `0.0` and `-0.0` as equal, so a sort keeps their order. So `nan.compare(1.0)` is not `0` while `nan < 1.0` is
  `false`, and `nan.compare(nan)` is `0` while `nan == nan` is `false`.

### No `int` to `float` step at a slot

An `int` is never accepted where a `float` is expected, also when it is a literal (Go accepts the constant). Write `1.0`, or
`x.into[float]()`:

```chezzi fragment
x: float = 1       # cannot assign int to variable of type float — write 1.0 (or x.into[float]())
y := [1, 2.5]      # list elements differ: int vs float — write 1.0 (or x.into[float]())
```

- This holds for every slot: a binding, an assignment, an argument (also through a fn value or to an `extern` `double`), a
  `return`, a `yield`, a default, an element, a `Channel`, `Shared` or `Atomic` value, one type parameter for two arguments
  (`mx(1, 2.5)`), the branches of an `if` or `match`, and an alias of `float`. The full list:
  [types](../syntax/02-variables-and-types.md#built-in-types).
- So a `float` slot always holds a real float: after `x: float = 3.0`, `x / 2` is `1.5`.
- **Operators on values do mix:** `2 * 1.5` is `3.0`, and `i * f`, `x + 1`, `f += 1` and `i < f` work.
- An `Any` slot keeps an `int` an `int`: `xs: List[Any] = [1, -2.5]` stores `1`.
- `float` to `int` loses digits and is a type error too: `y: int = 2.3`.
- A protocol slot takes a value that satisfies it, which is another rule: `b: Box[Named] = Box(A())`.

## Type rules

- **Return types.** A block body writes its return type, and without one it returns `()`. Only an inline body
  (`fn ten(): 10`) takes the type of its expression. See [bodies and return
  types](../syntax/03-operators-and-functions.md#bodies-and-return-types).
- **Joins.** The branches of `if` and `match`, the two sides of `??` and the elements of a literal must have one type.
  - Two `T!E` values join to `T!E`, and the error type stays as it is. Two different error types do not join.
  - A bare `!e` takes the type of a `T!E` beside it, and a literal `None` the type of a carrier beside it: `[None, ?7]` is
    `List[int?]`.
  - A carrier and a plain `T` do not join: `write ?x`, or `??x` at a `T??`.
- **A channel can hold a protocol type:** `Channel[Error]`, `Channel[int!]`, `Channel[Drawable]`. The receiver gets the same
  object that was sent.
- **Map keys and set elements** may be of any `Hashable` type. `Hashable` includes `Eq`, so a generic `[T: Hashable]` may use
  `Map[T, V]` and `Set[T]` and compare two `T`s.
- **Methods and hooks.** An enum has methods as a struct has. A type that lists a protocol and writes its method gets the
  operator: `Add` for `+`, `Comparable` for `<`. `Eq` for `==`. A type that lists `Eq`, `Stringable`,
  `Hashable` or `Comparable` and does not write the method gets it from its fields or payloads. Printing needs no list. See
  [hooks](../syntax/08-protocol-hooks.md#one-rule-for-every-hook).
- **There is no `newtype`** (it is an ordinary name). For a distinct type, use a struct with one field:

```chezzi
import Add from std.ops

struct Meters(Add) {
    v: float
    fn add(self, other: Meters) -> Meters {
        return Meters(self.v + other.v)
    }
}
```

- **Static methods.** A method whose first parameter is not `self` is called on the type: `Rect.square(5)`, `Email.parse(s)`.
  A protocol can require one, and a generic then calls `T.zero()`. See [static methods](../syntax/05-structs.md).
- **Type arguments go where the parameter is declared:** on the type (`Box[int].Has(5)`, `Box[int].empty()`) or on the member
  (`s.first[int, str](1, "x")`, `Box[int].make[str](x)`). `recv.name[X](args)` passes type arguments, but when `recv.name` is
  data it indexes and then calls: `h.fs[k](10)`. `?.` works the same way.

**Inference from the expected type.** The type of the slot fills the type parameters that the arguments leave open. The order
is: written type arguments, then arguments, then the slot.

```chezzi fragment
h: Heap[int] = Heap([], fn(x, y): x < y)
g: fn(int) -> int = ident      # a generic fn as a value; also ident[int]
n: int = parse("7")?           # through `?`, `??` and `else` it fills the value in the carrier
```

- It does not reach the receiver of a field, a hole in a string, or a bound of a range: `s: str = "{pick()}"` is
  `cannot infer type parameter T for 'pick'; add a result annotation or explicit type arguments`.
- A generic fn value with no type at the module level is an error on that line. A local one may get its type from a later
  use. See [function values](../syntax/04-function-values-and-control-flow.md#function-values).
- A constant takes the type of its slot, and must fit a C width: `constant 256 does not fit int8 (-128..127)`.

## Native FFI

An `extern "lib" { … }` block declares C functions. The library is loaded when the module starts, and the functions are
ordinary module names with checked types. A type that C cannot take is a compile error. Everything about it is in [C
FFI](../syntax/15-ffi.md): types, structs by value, callbacks, varargs, `ptr`, `owned_str` and `errno`. The memory functions
(`load_*`, `store_*`, `alloc`) are in `chezzi docs std.ffi`.

<a id="level-3-ffi-limits"></a>
**Level-3 FFI limits.** The main ones; the full list is under [Limits](../syntax/15-ffi.md#limits):

- `extern` is rejected where C `long` is 32 bits (Windows).
- C code is not memory-safe: a bad pointer, a double `free` or a wrong `owned_str` can crash the process. Only a `NULL` base
  pointer is checked.
- Two tasks can be inside C at the same time, so call only thread-safe functions.
- Not supported: a callback from another thread, `str` fields in a struct, a buffer that is freed for you, `realloc`, a
  deallocator of your own.

Design notes: [`ffi-and-packaging.md`](../../design/ffi-and-packaging.md).

## Type conversions & casting

There is no `as` operator (`as` only renames an import) and no cast from `Any` back to a type. A conversion is a method, so
it is always visible in the source.

### Built-in conversions

| Form | From → To | Failure |
|------|-----------|---------|
| `n.into[float]()`, `float.from(n)` | `int` → `float` | never fails; above 2^53 it rounds to the nearest float |
| `f.try_into[int]()`, `int.try_from(f)` | `float` → `int!` | rounds toward zero; an error for `NaN`, ±`inf` and a value outside `int`: `NaN is out of range for int` |
| `s.try_into[int]()`, `int.try_from(s)`, and the same for `float` | `str` → `int!`, `float!` | ignores spaces at both ends, takes `_` between digits; the errors: `cannot parse 'x' as int`, `'99999999999999999999' is out of range for int`, `cannot parse 'x' as float` |
| `int.from(b)`, `float.from(b)` | `bool` → `int`, `float` | never fails: `1` or `0`, `1.0` or `0.0` |
| `n.to_be_bytes(len, signed)`, `n.to_le_bytes(…)` | `int` → `bytes!` | `len` is 1 to 8, `signed` defaults to `false`; an error for a negative number without `signed`, a number that does not fit, a bad `len` |
| `int.from_be_bytes(b, signed)`, `int.from_le_bytes(…)` | `bytes` → `int!` | 0 to 8 bytes (`b""` is `0`); an error for more, or for an unsigned number above the largest `int` |
| `"{x}"` | anything → `str` | never fails; the same text as `print` |
| `ord(s)`, `chr(n)` | `str` ↔ code point | a bad input is a fault |
| `s.to_ord()`, `n.to_chr()` | `str` → `int?`, `int` → `str?` | a bad input is `None` |

- **Nothing converts to `bool`.** Test the value: `x != 0`, `s.len() > 0`. `if 0` is a type error.
- **A `bool` is not a number:** `true + 1` is a type error.
- There is no `int.from(float)`: that conversion can fail, so it is `int.try_from(f)`. There is no `str.from(x)`: write
  `"{x}"`.
- A static method that a built-in type does not have is `type 'bool' has no static method 'zz'`, with the name that you wrote
  (an alias too).

**A call on the name of a scalar type gives its zero value:** `int()` is `0`, `float()` is `0.0`, `str()` is `""`, `bool()`
is `false`, `bytes()` is `b''`. With an argument it is the error `int() takes no argument`, and the help says what to write:

| Call | Help |
|----------|-----------------|
| `int(x)` on a `float` / a `str` | ``convert with `x.try_into[int]()`, which gives int!`` |
| `float(x)` on an `int` / a `str` | ``convert with `x.into[float]()`, which gives float`` / ``convert with `x.try_into[float]()`, which gives float!`` |
| `int(x)` / `float(x)` on a `bool` | ``a bool is not a number; write `int.from(x)` `` / `` `float.from(x)` `` |
| `str(x)` | ``render the value with `"{x}"` `` |
| `bool(x)` | ``test the value: write `x != 0` `` for a number, `` `x != None` `` for an optional, `` `x.len() > 0` `` for a type with `len` |
| `T(x)` where `x` is already a `T` | `the argument is already an int` (and so on) |
| any other argument | `List[int] does not convert to int` (and so on) |

### Built-in types have the protocol methods

A built-in type satisfies the std protocols that its declaration lists, and has their methods: `(5).str()`, `(5).add(1)`,
`xs.index(0)`. The methods work on the value, in a generic body and through a protocol type.

| Protocol | Method | Same as |
|---|---|---|
| `Add` `Sub` `Mul` `Div` `Mod` `Neg` | `add` `sub` `mul` `div` `mod` `neg` | `+ - * / %`, unary `-` |
| `BitAnd` `BitOr` `BitXor` `Shl` `Shr` | `bitand` `bitor` `bitxor` `shl` `shr` | `& \| ^ << >>` |
| `Eq`, `Comparable` | `eq`, `compare` | `==`; `compare` gives the order of `sort()` |
| `Index`, `IndexSet` (includes `Index`), `Slice` | `index`, `set_index`, `slice` | `c[k]`, `c[k] = v`, `c[r]` for a `Range` |
| `Contains`, `Iterable` | `contains`, `iter` | `x in c`, `for` |
| `Stringable`, `Hashable`, `Error` | `str`, `hash`, `error` | `"{x}"`, the hash of a map key, the message |

- The method and the operator give the same value and the same faults. One difference: both sides of a method have one type,
  so `(5).add(1.5)` is a type error and `5 + 1.5` is `6.5`.
- **An operator accepts a built-in type exactly when the type satisfies the protocol:** `"a" + "b"`, `[1] + [2]` and
  `b"a" + b"b"` use `Add`, `{1} - {2}` uses `Sub`, `{1} | {2}` uses `BitOr`, `98 in b"abc"` uses `Contains`.
- A method that your type defines itself always wins.
- `eq(self, other: Self) -> bool` on your type that lists `Eq` is its `==`. An `eq` with a generic parameter is an ordinary method, but
  `a.eq(b)` under a bound `[T: Eq]` is always `==`.
- The number that `x.hash()` gives is not specified: it can be negative, and can change with the build. Equal values have
  equal hashes.
- A raw collection has no `next()`. Use `for`, or take a cursor with `.iter()`.
- **A built-in type never satisfies a protocol of yours:** a `List` has `len()`, but it does not satisfy your
  `protocol HasLen`.
- `Error.origin`, `Eq.ne` and `Sized.is_empty` are [defaults](../syntax/07-protocols.md): a type that lists the protocol has
  them and need not write them.

### `From` and `TryFrom`: a conversion on the target

`std.convert` has four protocols. A type lists the ones it provides, once per other type:

| From `A` to `B` | Can fail | Written as | Called as |
|---|---|---|---|
| on the target `B` | no | `fn from(x: A) -> Self` | `B.from(a)` and `a.into[B]()` |
| on the target `B` | yes | `fn try_from(x: A) -> Self!` | `B.try_from(a)` and `a.try_into[B]()` |
| on the source `A` | no | `fn into(self) -> B` | `a.into[B]()` only |
| on the source `A` | yes | `fn try_into(self) -> B!` | `a.try_into[B]()` only |

**Write `from` or `try_from`.** The call on the source is made from it, for built-in types too:

```chezzi
import From from std.convert

struct Money(From[int]) {
    cents: int
    fn from(x: int) -> Money {
        return Money(x * 100)
    }
}

a := Money.from(5)
b := 5.into[Money]()           # the same call
c: Money = 5.into()            # the slot names the target
n := "42".try_into[int]()      # int.try_from("42")
x: float = 7.into()            # float.from(7)
```

- `a.into[B]()` runs `B.from(a)`, and picks the overload as that call does. The caller needs no import. With a bound
  `[T: From[A]]`, `a.into[T]()` is `T.from(a)`.
- Write `into` on the source only for a target that you cannot change. The opposite does not hold: an `into` gives no `from`.
- `from` and `try_from` do not stand in for each other: `"5".into[int]()` is
  ``type str has no into for int: the conversion can fail, so write `.try_into[int]()` ``.
- **One pair has one conversion of each kind.** `B.from(x: A)` beside an `A.into -> B` is the error
  `two conversions from A to B`, and so is `B.try_from(x: A)` beside an `A.try_into -> B!`. A `from` beside a `try_into` is
  legal: the names differ.
- A `from` whose body converts its own parameter to its own type, `return x.into[B]()`, calls itself. That is a
  warning when the body does nothing else with the parameter.

```chezzi
import From from std.convert

struct Rat(From[int], From[str]) {
    n: int
    d: int
    fn from(x: int) -> Rat {
        return Rat(x, 1)
    }
    fn from(x: str) -> Rat {
        return Rat(x.len(), 3)
    }
}

a := Rat.from(3)               # the int overload: Rat(3, 1)
b := Rat.from("ab")            # the str overload: Rat(2, 3)
c := Rat.from[str]("ab")       # names the overload
d := [1, 2].map(Rat.from)      # the fn type of the slot picks

fn make[T: From[int]](n: int) -> T {
    return T.from(n)
}

r: Rat = make(5)
```

**Declare:**

- The list needs the import, and so does a bound. A caller needs no import.
- With no such protocol in the list, a second method of one name is `method 'from' is already defined`. Any [parameterized
  protocol](../syntax/08-protocol-hooks.md#a-parameterized-protocol-keys-overloads) allows overloads in this way.
- `from` is static. An instance `from(self, …)` does not satisfy the protocol.
- Each overload has one parameter with the name `x`, of a concrete type (not a type parameter), and returns `Self`, or
  `Self!` for `try_from`. Otherwise: `an overloaded from returns Self, found int`,
  `an overloaded try_from returns Self!E, found Rat`. A `from` that can fail is a `try_from`.
- **Two overloads may not accept one value:** `conflicting from for int: from(x: int) at 3:8`. `int` and `int?` do not
  overlap, because nothing wraps on its own. These do: `int?` and `str?` (by `None`), two `T!E` with the same `T`, or `int?`
  and `int!str` (by `?3`), a protocol and a type that satisfies it, and any two protocols.

**Call:**

- `Rat.from(x)` runs the overload whose parameter takes `x`. There is no `int` to `float` step: `Rat.from(1.5)` is
  `type Rat has no from for float (it has: int, str)`.
- An argument that fits two overloads, such as `[]` for `List[int]` and `List[str]`, is `type annotations needed`.
- `Rat.from[S](x)` names the source type, also when there is only one `from`. On a generic type `S` fills the parameter of
  the type: for `fn from(x: T) -> Box[T]`, `Box.from[int](3)` is a `Box[int]`. On a method that no listed protocol keys it is
  `method 'make' takes no type argument(s)`.
- As a value, `Rat.from[int]` is one fn. `Rat.from` takes the overload that fits the fn type of its slot:
  `f: fn(int) -> Rat = Rat.from`. With no fn type there it is `type annotations needed: Rat.from has 2 overloads (int, str)`.
- A trace and every message use the name `from`.

**Use as a bound:**

- `From[S]` and `TryFrom[S]` are only bounds. As the type of a value, a field, an element or an alias they are
  `protocol 'From' has a static method and can only be used as a bound, not a value type`. The same holds for a protocol that
  embeds one.
- `T.from(x)` runs the method of the real type. `[T: From[int] + From[str]]` has both, and the argument picks.
- The declared type must match exactly: a type with only `from(x: int?)` meets `From[int?]` and not `From[int]`.
- In `[S, T: From[S]]` the argument picks `S` for a type with several overloads. When no argument has the type `S`, or it
  fits two overloads, write the type arguments or annotate the value.
- What such a generic cannot do (a type parameter of the enclosing type, a use as a fn value, an open `T`) is in [static
  requirements](../syntax/05-structs.md).
- `int` satisfies `From[bool]`, `TryFrom[str]` and `TryFrom[float]`, and `float` satisfies `From[int]`, `From[bool]` and
  `TryFrom[str]`, so `lift[int](true)` works for
  `fn lift[T: From[bool]](b: bool) -> T`.

### `Into` and `TryInto`: a conversion on the source

```chezzi
import Into, TryInto from std.convert

struct Rat(Into[float], Into[str], TryInto[int]) {
    n: int
    d: int
    fn into(self) -> float {
        return self.n.into[float]() / self.d.into[float]()
    }
    fn into(self) -> str {
        return "{self.n}/{self.d}"
    }
    fn try_into(self) -> int! {
        if self.d != 1 {
            return !"{self.n}/{self.d} is not an int"
        }
        return ?self.n
    }
}

r := Rat(1, 2)
x := r.into[float]()       # 0.5
s: str = r.into()          # "1/2": the annotation picks
n := r.try_into[int]()     # an error value: 1/2 is not an int
```

**Which overload runs:**

1. `[T]` picks the one that returns exactly `T`. It wins over an annotation.
2. Without it, the type of the slot picks: `f: float = r.into()`, `n: int! = r.try_into()`. The same holds under `?.`:
   `d: str? = q?.into()`.
3. Under `?`, `??` or `else` the slot names the value inside a carrier: `n: int = r.try_into()?`, and
   `k: int = r.into() ?? 7` picks an `into(self) -> int?`.
4. With neither: ``into on Rat needs a target type: write `.into[T]()` ``. A slot that names no type does not help:
   `print(r.into())`, `id(r.into())`, `"{r.into()}"`.

A target that the type has no `into` for is converted by the `from` of the target. When there is none, the error is
`type Rat has no into for P (it has: float, str)`. `Rat.into[float](r)` is the same call through the type, for the `into`s
that `Rat` declares.

**Other rules:**

- In a set, each `into` takes only `self` and returns a concrete type (not a type parameter). An `into` that returns a `T!E`
  is `an overloaded into returns T, found float!; a fallible conversion is try_into`.
- Two with one target are `conflicting into for float: into(self) -> float at 3:8`.
- **One `into` is a plain method:** `r.into()`, and `[r].map(Rat.into)` works. `[T]` is legal when the type lists `Into[T]`.
  A method `into` on a type that lists no such protocol may take more parameters. `struct Box[T](Into[T])` with
  `fn into(self) -> T` gives an `int` for `Box(7).into[int]()`.
- A method or a field `into` on a type that lists no such protocol is the type's own, and is never replaced.
- **A `from` on the target does not satisfy a bound `[S: Into[float]]`.** Write `[S, T: From[S]]`.
- **Several `into`s do not satisfy a bound `[S: Into[float]]`** or a slot of the type `Into[float]`, because only the call
  can pick the target. A type with one `into` does satisfy them.
- As a value, `Rat.into` takes the overload that fits the fn type of its slot: `f: fn(Rat) -> float = Rat.into`. A slot that
  leaves the result open, as in `[r].map(Rat.into)`, is `type annotations needed: Rat.into has 2 overloads (float, str)`.
  `r.into` without a call is never a value, as for every method.
- A static `fn into(x: …)` is an ordinary static method, and two of them are `method 'into' is already defined`.
- A trace and every message use the name `into`.
