# Chezzi: JIT benchmarks

Measurements of the JIT's coverage and of its compile rule. The rules to measure are in
[`benchmarks.md`](benchmarks.md#measurement-rules).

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
