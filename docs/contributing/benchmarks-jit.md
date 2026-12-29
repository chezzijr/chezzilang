# Chezzi: JIT benchmarks

Measurements of the JIT's coverage and of its compile rule, and of string reads by position. The rules to measure are in
[`benchmarks.md`](benchmarks.md#measurement-rules).

## Small functions that return `T?` or `T!` (2026-12-29)

Base `b3e48016`, default release build (JIT on), pinned to one CPU, base and branch interleaved, median of 5. User
cycles per loop step, 5M steps; an empty step with `t += i` takes 23. `f` is `if i < 0 { return None }; return ?i`.

| loop step | base | now |
|---|---:|---:|
| `t += f(i)`, `f` returns an `int` | 37 | 37 |
| `t += f(i)?` | 299 | 39 |
| `match f(i)`, `f` returns `int!str` | 287 | 41 |
| `t += f(i) ?? 0` | 333 | 76 |
| `t += p.peek() ?? 0`, a method with `xs.len()` and `xs[i]` | 572 | 187 |
| `if p.pos < p.items.len() { t += p.items[p.pos] }` | 226 | 87 |

`??` costs more than `?`, because the `t` of `t +=` goes to `vm.stack` where a block ends. Of the 187 cycles of `p.peek()`,
about 110 are the dispatch of any inlined method: `t += p.at()`, a method that returns a field, takes 132-139.

The bench `option_fn` (new) takes 747 Mcycles, 1934 before (-61%). `str_scan` runs 16% fewer instructions (-9% cycles:
its constant texts no longer go through `vm.stack`). No other bench runs over 1% more instructions, and none is over 5%
slower.

A body that leaves compiled code at every call costs more than the call did: `r[i]` on a type with its own `index` takes
1220 cycles per step in a function (1137 before, +7%) and 1410 in a method (1153, +22%). A rule that refuses such a body,
like the one for `len`, would also refuse `xs[i]` on lists in each program with such a type.

Compile time, total cycles of the program with `CHEZZI_JIT_HOT=0`: a function with 300 calls of `f(i) ?? k` +4.8%, one with
300 `xs.len()` +9.1%, one with 300 calls of an `int` function -2%.

## Letter positions in non-ASCII text (2026-12-29)

Base `61e14aec` against the position table (`CpIndex`, `src/vm/chzstr.rs`), release, load average 7-20 on
28 cores. The read is `for i in 0..s.len() { if s[i] == ch { n += 1 } }` over one string, median of 3 (base)
and 5 runs.

| string | base | table |
|---|---|---|
| 40,000 `a` | 9 ms | 10 ms |
| 20,000 `é` | 633 ms | 4.4 ms |
| 40,000 `é` | 2,483 ms | 8.5 ms |
| 80,000 `é` | 9,114 ms | 16 ms |

The cost is one more allocation for a non-ASCII string of 256 bytes or more. 500,000 strings built with
`"{base}{i}"`, whole process, `hyperfine`, median:

| strings | base | table |
|---|---|---|
| ~54 bytes, kept (30 runs) | 432 ms | 435 ms |
| ~54 bytes, dropped (30 runs) | 324 ms | 333 ms |
| ~306 bytes, kept (8 runs) | 701 ms | 822 ms |
| ~306 bytes, dropped (8 runs) | 408 ms | 487 ms |

With the table's box on every non-ASCII string over 22 bytes, the first row took 50% longer and the second
24%, so shorter strings have none.

## Enums, structs and tuples without an object (2026-12-28)

Base `05c755ba`, default release build (JIT on), pinned to one CPU, base and branch interleaved, median of 5, load
average 7-13. User cycles per loop step, 5M steps; an empty step with `t += i` takes 23.

| loop step | base | now |
|---|---:|---:|
| `t += m.get(1) ?? 0`, an `int` key that is there | 258 | 116 |
| `t += m.get(2) ?? 1`, no such key | 573 | 108 |
| `match m.get(1)` | 234 | 95 |
| `v := m.get(1) else { return None }` | 241 | 97 |
| `t += m.get(1)?` | 449 | 103 |
| `match ?i` | 158 | 30 |
| `p := P(i, 1)`, `t += p.x` | 350 | 28 |
| `a, b := (i, 1)`, `t += a + b` | 636 | 41 |

`??` costs more than `match`: the `t` of `t +=` is an operand below it, and operands go to `vm.stack` where a block ends.

| bench | base (Mcycles) | now | cycles | instructions |
|---|---:|---:|---:|---:|
| `virtual_obj` (new) | 3078 | 654 | -79% | -77% |
| `live_list` | 262 | 145 | -45% | -46% |
| `mixed_ops` | 946 | 649 | -31% | -28% |
| `map_methods` | 1835 | 1630 | -11% | -8% |
| `buffered_write` | 4001 | 3787 | -5% | -5% |

No other bench runs over 1.6% more instructions, and none but `defer` is over 5% slower. `defer` takes 7.7% more cycles
(median of 15) for the same instructions, and 1.5% more with `CHEZZI_JIT=0`: its time is in the interpreter, and more
of its code is decoded again instead of read from the CPU's micro-op cache, so the likely cause is where the new
binary puts that code. The gain is small in real programs, because few sites qualify:
[`value-structs.md`](../design/value-structs.md) §5.

Compile time, total cycles of the program with `CHEZZI_JIT_HOT=0`:

| functions | cycles |
|---|---:|
| 200 that need a real struct and list | +1% |
| 200 with one struct, tuple, `m.get` and `match` | -20% |
| 4 with 50 loops of these each | -31% |
| 10 with 60 local structs and 60 `if`s | -47% |
| 1 with 40 tuples of 8, alive over 400 additions | -14% |

Without `MAX_BUILT` (`src/vm/jit_virtual.rs`) the last program took about 10 times as long as on the base.

## Known number types in loops (2026-12-27)

Base `7a991177`, default release build (JIT on), base and branch interleaved, median of 5, user Mcycles,
load average 4-19.

| bench | base | now | cycles | instructions |
|---|---:|---:|---:|---:|
| `float` | 381 | 173 | -55% | -58% |
| `loop` | 481 | 358 | -26% | -27% |
| `primes` | 619 | 507 | -18% | -28% |
| `struct` | 335 | 282 | -16% | -6% |
| `small_fn` | 1018 | 884 | -13% | -15% |
| `for_range` (3 runs) | 785 | 734 | -7% | -15% |

No other bench is more than 2.5% slower, and no instruction count grows by more than 0.4%. A loop with a `recover` in
its body takes 4% more cycles (10% in one run): it goes back into compiled code at each step, and each time tests its locals.

Compile time, total cycles of the program with `CHEZZI_JIT_HOT=0`:

| functions | cycles |
|---|---:|
| 200 with 1 loop, 3 locals | -25% |
| 30 with 8 loops, 4 locals each | +10% |
| 20 with 1 loop, 18 locals, 22 `if`s | 0% |
| 1 with 1 loop, 50 locals, 500 `if`s | -38% |

Two rules keep it there: block starts with the same facts share one entry test (without it the third row is +420%),
and a function has at most 1000 facts (`MAX_FACTS`; without it the last row is 20 times slower).

Cycles per step of hand-made Cranelift twins of three loops, which say where the time goes:

| loop | as before | no slot traffic | also no tag tests | same, but each write stores the slot (built) | also no overflow test | also no loop check |
|---|---:|---:|---:|---:|---:|---:|
| `loop` | 17.2 | 18.3 | 11.2 | 13.2 | 6.2 | 2.0 |
| `primes` | 60.7 | 59.6 | 50.2 | 50.7 | 43.6 | 29.5 |
| `float` | 101.2 | 115.3 | 24.1 | 37.3 | 24.1 | 18.0 |

## Inlined calls (2026-12-27)

Base `6173dbd6`, default release build (JIT on), pinned to one CPU, base and branch interleaved, median of 5, load
average about 12. Cycles per loop step, one call of a small function against the same work written in the loop:

| the function has | base | now | by hand |
|---|---:|---:|---:|
| a straight line (`a + b`) | 185 | 40 | 29 |
| an `if` | 172 | 45 | 34 |
| a `match` (two calls per step) | 364 | 72 | 91 |
| a field write | 177 | 49 | 42 |

| bench | base Mcycles | now | base Minstr | now | cycles |
|---|---:|---:|---:|---:|---:|
| `small_fn` | 4309 | 1012 | 14320 | 3839 | -77% |
| `enum` | 3793 | 2572 | 10770 | 7343 | -32% |
| `mixed_ops` | 949 | 913 | 2363 | 2311 | -4% |
| `poly_method` | 1050 | 1082 | 3062 | 3163 | +3% |

`poly_method` runs 25 more instructions per inlined method call; the cause is not isolated. In the other
23 benches the instruction count grows by at most 1.8% and the cycles by at most 2.4% (`closure`).

## Direct object access (2026-12-26)

Base `1e8d1e87`, default release build (JIT on). User CPU ms, median of 5 [min-max], base and branch interleaved in
both orders. The load average was 30-43, so read the instruction counts first: they repeat within 1%.

| bench | base ms | now ms | base Minstr | now Minstr | instructions |
|---|---:|---:|---:|---:|---:|
| `enum` | 5136 [4691-5847] | 1750 [1438-2589] | 31676 | 10629 | -66% |
| `struct` | 371 [333-408] | 151 [137-166] | 2561 | 790 | -69% |
| `toplevel` | 719 [640-1184] | 332 [279-439] | 4897 | 2111 | -57% |
| `for_range` | 796 [655-939] | 337 [295-415] | 4970 | 2255 | -55% |
| `loop` | 364 [351-405] | 193 [187-204] | 3511 | 1842 | -48% |
| `primes` | 341 [311-388] | 225 [223-239] | 2011 | 1110 | -45% |
| `poly_method` | 1280 [902-1748] | 718 [641-908] | 6272 | 4147 | -34% |
| `list` | 433 [403-449] | 252 [234-264] | 2697 | 1829 | -32% |
| `str_scan` | 736 [710-818] | 606 [527-906] | 4444 | 3531 | -21% |
| `mixed_ops` | 657 [544-975] | 557 [472-581] | 3414 | 2846 | -17% |
| `map_str` | 342 [327-451] | 260 [250-341] | 2042 | 1710 | -16% |

CPython 3.14.7 takes 5022 ms for `enum`. `closure` runs 1.4% more instructions, and no other bench runs more.
With `CHEZZI_JIT=0` every count is at most 0.2% higher than on the base.

Cycles per loop step, the best of 12 runs:

| loop body | base | now |
|---|---:|---:|
| empty | 40 | 17 |
| `t += p.x`, 4-field struct | 78 | 36 |
| `t += s.a`, 2-field struct | 76 | 34 |
| `t += xs[0]` | 153 | 36 |

## Everyday shapes (2026-12-25)

Base `523c9293`, default release build (JIT on), CPython 3.14.7, user CPU ms from
`perf stat -e task-clock:u`, median of 5 [min-max], base and branch interleaved in both orders, load average 5-9.

| bench | base ms | now ms | speedup | CPython ms | now ÷ CPython |
|---|---:|---:|---:|---:|---:|
| `for_range` | 1373 [1336-1463] | 553 [552-648] | 2.5× | 459 | 1.2× |
| `toplevel` | 2036 [2020-2086] | 588 [578-620] | 3.5× | 983 | 0.6× |
| `str_scan` | 1251 [1183-1296] | 630 [587-640] | 2.0× | 97 | 6.5× |
| `mixed_ops` | 919 [888-952] | 521 [481-711] | 1.8× | 242 | 2.2× |
| `float` | 2161 [2139-2204] | 2191 [2165-2222] | 1.0× | 606 | 3.6× |

A float was a heap box in this measurement, so `float` deopts at each operation ("Inline floats" below
changed that). A loop that calls a small float function runs 2% more instructions than on the base. The other 11 benches of the driver stay within 5% of the base
(pinned cycles where the wall figures were noisier).

## Recursion (2026-12-25)

A deopt in a nested compiled call used to restart the whole chain of calls, once per level. Now the chain
becomes interpreter frames and nothing runs again (`run_compiled`, `src/vm/jit_host.rs`). Same method as
above, load average 11. "Coverage" is `303d9ed8`, the commit before the fix. CPython takes 216 ms for `recurse`.

| program | base | coverage | now | JIT off |
|---|---:|---:|---:|---:|
| `recurse` (ms) | 9224 | 11671 | 359 | 457 |
| float result, 20 deep (Minstr, 200k calls) | 552 | 1380 | 427 | 534 |
| float result, 1000 deep | 548 | 16345 | 402 | 531 |
| int result past 2^62, 1000 deep | 16421 | 16225 | 341 | 471 |
| int method, 1000 deep | 15748 | 15654 | 223 | 465 |

The other benches run at most 2% more instructions than before the fix.

## Inline floats (2026-12-25)

A float in about 1.73e-77 to 2.31e77 lives in the value word (`src/vm/value.rs`), and compiled code computes
on it directly (`src/vm/jit_float.rs`). Base `1e8d1e87`, user CPU ms, median of 7, base and branch
interleaved in both orders, load average 6.

| bench | base ms | now ms | base Minstr | now Minstr | CPython ms |
|---|---:|---:|---:|---:|---:|
| `float` | 2095 | 231 | 16822 | 1683 | 610 |
| `loop` | 347 | 356 | 3510 | 3531 | |
| `fib` | 157 | 164 | 1266 | 1267 | |
| `primes` | 312 | 298 | 2011 | 1913 | |
| `toplevel` | 580 | 576 | 4897 | 4810 | |

The word alone, with each operation still a deopt, takes `float` to 1387 ms (best of 3). The other
benches with a twin run at most 2% more instructions. Outside the range each operation still deopts.

## A loop after a big heap died (2026-12-29)

Not a JIT measurement, like the next section. A sweep walked every slot the program ever made; now it walks only the
blocks of 64 slots that hold an object or a cached slot (`FreeList`, `src/vm/heap_core.rs`). Base `01e45b0a`, load average
2-3 on 28 cores (base: 14-20). The program drops a list of strings of about 30 bytes, then times rounds of `s := "{base}{i}"`; the usual
round of 5.

| dropped strings | steps per round | base | now |
|---|---|---:|---:|
| 0 | 100k | 0.05 s | 0.04 s |
| 500k | 100k | 19.4 s | 0.04 s |
| 1M | 200k | 5 rounds not done after 100 s | 0.08 s |

11 benches run within 0.9% of the base's instructions. When to collect did not change: a later collection was tried first,
and a program that leaves files unclosed then ran out of file descriptors.

## A big live list (2026-12-26)

Not a JIT measurement; it is here because `benchmarks.md` is full. The collector's object goal now also counts the
live bytes, without the text of strings (`HeapCore::record_live`, `src/vm/heap_core.rs`). Base `cb04effc`, user CPU ms, median of 7, both orders.

| program | base ms | now ms | base Minstr | now Minstr | peak RSS MB |
|---|---:|---:|---:|---:|---:|
| `live_list` (CPython 151 ms) | 1142 | 173 | 15053 | 1309 | 32 → 41 |
| 200k steps beside a list of 200k NaN | 3753 | 141 | 27773 | 936 | 32 → 36 |
| 200k steps beside a map of 200k ints | 478 | 158 | 3649 | 676 | 40 → 45 |

The other 28 benches run within 0.5% of the base's instructions. Most peak at the same RSS; `hof_nursery` takes 3 MB more
(26.3 to 29.5 MB) and `hof` 2 MB.

## Defaults, writes, characters and list callbacks (2026-12-25)

Base `1e8d1e87`, median of 5 runs (3 for `hof`), same method as above, load average 5-10. The first two programs make 3M
calls in a loop; without the default, or with a read in place of the write, they take 1855 and 2189 Minstr.

| program | base ms | now ms | base Minstr | now Minstr |
|---|---:|---:|---:|---:|
| a function with a default parameter | 667 | 236 | 5446 | 1871 |
| a function that writes a field | 683 | 362 | 5327 | 2927 |
| `str_scan` | 583 | 346 | 4447 | 2801 |
| `mixed_ops` | 516 | 424 | 3414 | 2902 |
| `hof` | 975 | 418 | 5261 | 2679 |

The other benches run at most 1.3% more instructions than on the base. The list copy in `map`, `filter` and
`fold` stays: 3M elements copy in under 37 ms.

## An `int` key found in compiled code (2026-12-26)

Base: this branch before the change (`a14287d1`), user instructions, one run each. A row is a loop of 5M steps over 8 or 9
`int` keys.

| operation | base Minstr | now Minstr | change |
|---|---:|---:|---:|
| `m[k]` | 3378 | 1056 | -69% |
| `m[k] = v` | 3939 | 923 | -77% |
| `m[k] += 1` | 6931 | 1408 | -80% |
| `k in m` | 3881 | 1379 | -64% |
| `m.contains(k)` | 5531 | 2197 | -60% |
| `m.get(k) ?? 0` | 7392 | 4323 | -42% |
| `x in s` | 3724 | 1372 | -63% |
| `s.contains(x)` | 5104 | 2150 | -58% |
| bench `map` | 886 | 429 | -52% |
| bench `map_methods` | 6688 | 4661 | -30% |
| bench `set` | 4281 | 3077 | -28% |

`insert` and `remove` are unchanged. A new key is searched twice, once inline and once by the helper: `many_map` (1M new
keys) runs 2.6% more instructions and 5.7% more cycles (median of 9), `map_str` 1.6% and 2.8%. The other benches run at
most 0.6% more instructions.

## Map and Set methods, and `in` (2026-12-26)

Base `80555c13`, user instructions (`perf stat -e instructions:u`), one run each; the box was too loaded for times. A row
is a loop of 5M steps over 8 or 9 `int` keys.

| operation | base Minstr | now Minstr | change |
|---|---:|---:|---:|
| `m.get(k) ?? 0` | 16829 | 13723 | -18% |
| `m.contains(k)` | 9000 | 5929 | -34% |
| `k in m` | 5819 | 4344 | -25% |
| `m.insert(k, v)` | 13665 | 9816 | -28% |
| `m.remove(k)`, key missing after the first pass | 10079 | 6204 | -38% |
| `s.insert(x)` | 8515 | 5430 | -36% |
| `s.contains(x)` | 8587 | 5502 | -36% |
| `x in s` | 5661 | 4187 | -26% |
| bench `map_methods` | 11880 | 8799 | -26% |
| bench `set` | 6962 | 4637 | -33% |

`m[k]`, `m[k] = v` and `m[k] += 1` did not leave compiled code before and are unchanged. The other benches run more
instructions by a small, steady amount: `list` +3.0%, `poly_method` +1.6%, `unique` +1.5%, `map_str` +1.2%. The cause is not
known; no single function stands out in the profile.

## When a proto is compiled (2026-12-25)

A compile costs millions of instructions, so a proto is compiled after 1000 entries plus loop back-edges
(`DEFAULT_HOT`, `src/vm/jit_heat.rs`), times its length over 8 ops. Without the length factor a module body
of 3000 lines with one 3000-step loop took 1410 ms; it takes 108 ms with it, and 106 ms with the JIT off.
The table is from before that factor: one threshold for every proto. User CPU ms, median (5 runs above the line, 3 below), load average 6,
one binary with `CHEZZI_JIT_HOT` set; "base" is `523c9293`, which compiled on the first entry.

| program | base | JIT off | 200 | **1000** | 2000 | 5000 |
|---|---:|---:|---:|---:|---:|---:|
| 100 functions, one call each | 114 | 39 | 36 | **36** | | 36 |
| `empty` | 24 | 25 | 23 | **24** | | 25 |
| `fib` | 194 | 510 | 203 | **196** | | 206 |
| `loop` | 373 | 1847 | 359 | **373** | | 382 |
| `poly_method` | 838 | 2992 | 823 | **838** | | 842 |
| 100 functions, 500 calls each | | 56 | 113 | **63** | 57 | 53 |
| 100 functions, 3000 calls each | | 164 | 130 | **159** | 172 | 212 |
| 20 functions, 20k calls each | | 184 | 85 | **91** | 98 | 103 |
| 100 functions, one 500-step loop each | | 43 | 114 | **50** | 44 | 44 |
| 100 functions, one 3000-step loop each | | 73 | 113 | **138** | 153 | 77 |
| 20 functions, one 20k-step loop each | | 78 | 55 | **55** | 55 | 65 |

Over the last six rows 1000 runs the fewest instructions (2050 M; 200: 2286 M, 2000: 2282 M, 5000: 2510 M).
Every threshold has a band just above it where a compile does not pay back: about 0.7 ms per function.
