# Benchmarks

The current numbers and how to measure. Older measurements, per change, are in git:
`git log -- docs/contributing/benchmarks.md docs/contributing/benchmarks-jit.md`. Open levers are in
[`backlog.md`](backlog.md#performance). The harness is [`benches/`](../../benches/README.md).

After a perf change, replace the rows it moved, and give the date and the commit. Do not add a section per change: put the
before and after in the commit message.

## How to measure

```sh
cargo run --release --bin chezzi -- run benches/run.chz        # every chz/py pair, with hyperfine
cargo run --release --bin chezzi -- run benches/run.chz --jit  # also JIT on against CHEZZI_JIT=0
perf stat -e instructions:u ./target/release/chezzi run benches/chz/loop.chz   # repeats within 1%
python3 benches/sched/ab_pair.py <base> <branch> 5 benches/sched/churn2.chz:4   # scheduler, at 4 workers
RUNS=3 python3 benches/maxrss.py <cmd>                         # peak memory
```

1. Measure release binaries only.
2. Build the base into its own `CARGO_TARGET_DIR` and call both binaries by absolute path. `benches/run.chz` rebuilds
   `./target/release/chezzi`, so it cannot time a saved base.
3. Name base and branch in one `hyperfine` call, pinned (`taskset -c 2`), and run it again in the other order. Two sessions at two
   loads gave a false 5-9% "regression".
4. Take at least 5 runs per side before you claim a difference. Report the median and the spread, both commits and the load
   average.
5. Gate a small change on `instructions:u`. Code placement alone moves `fib` and `loop` by 4-5% in time, and up to 1.6%
   in instructions. Compare cycles too: a change with the same instruction count can cost 30%
   ([`lzcnt`](backlog.md#rules-for-every-lever)).
6. A lever often moves another bench than predicted. Record "no gain" too.

Budgets used so far: +1% instructions per bench, +3% time per scheduler bench. More needs the owner; the standing exception
is in [`PROGRESS.md`](../../PROGRESS.md) "Owner decisions".

`tests/bench_coverage.rs` and `tests/difftest.rs` find the files of `benches/chz/` and `benches/py/` by name.

## Current numbers

### Time

Milliseconds, median of 5, 2026-12-29 at `05662543`: release build, `hyperfine -N --warmup 1`, each command pinned to one CPU of a
Broadwell E5-2680 v4, load average 11 to 15 on 28 cores (`bool_list`: 2026-12-30, load 3). CPython 3.14.7. The
spread is under 10% of the median, but for `poly_method` and `small_fn` with the JIT off and `unique` and `toplevel` in CPython.

| bench | what it does | Chezzi | `CHEZZI_JIT=0` | CPython | Chezzi ÷ CPython |
|---|---|---:|---:|---:|---:|
| `fib` | recursive calls, fib(30) | 161 | 490 | 168 | 0.96 |
| `str` | interpolation and `join`, 500k parts | 202 | 272 | 146 | 1.38 |
| `primes` | `while` and `%`, primes below 200k | 187 | 1321 | 610 | 0.31 |
| `loop` | int add, 20M steps | 134 | 2047 | 1675 | 0.08 |
| `list` | push and sum, 2M items | 205 | 565 | 294 | 0.70 |
| `struct` | field reads and writes | 103 | 1028 | 302 | 0.34 |
| `enum` | build an enum and `match` it | 918 | 4037 | 4517 | 0.20 |
| `poly_method` | a method call on 4 types | 387 | 1790 | 599 | 0.65 |
| `map` | int keys: 200k inserts, 1M reads | 89 | 276 | 147 | 0.61 |
| `map_str` | str keys, 1M get and add (2026-12-30, load 1) | 60 | 401 | 125 | 0.48 |
| `map_remove` | fill and empty a map of 200k | 528 | 837 | 293 | 1.80 |
| `map_methods` | `insert`, `contains`, `get`, `remove` | 539 | 1536 | 465 | 1.16 |
| `set` | set methods and `in` | 445 | 1066 | 498 | 0.89 |
| `unique` | `List.unique()`, 500k ints | 95 | 154 | 89 | 1.07 |
| `for_range` | a sieve with `for i in a..b` | 265 | 1288 | 468 | 0.57 |
| `bool_list` | a sieve that reads and writes a `List[bool]` | 209 | 2780 | 980 | 0.21 |
| `float` | float add and multiply | 70 | 1317 | 577 | 0.12 |
| `str_scan` | `for c in s`, 2.6M characters (2026-12-30) | 113 | 398 | 85 | 1.33 |
| `toplevel` | a loop over globals | 257 | 1936 | 1045 | 0.25 |
| `mixed_ops` | many everyday operations | 230 | 867 | 249 | 0.92 |
| `small_fn` | calls of small functions | 306 | 7504 | 4486 | 0.07 |
| `recurse` | deep int and float recursion | 209 | 390 | 206 | 1.01 |
| `live_list` | garbage beside a live 400k list | 64 | 197 | 111 | 0.58 |
| `virtual_obj` | an option, struct or tuple read at once | 236 | 2751 | 967 | 0.24 |
| `option_fn` | small functions that return `T?` | 278 | 2492 | 727 | 0.38 |
| `empty` | startup | 21 | 21 | 17 | 1.24 |
| `closure` | build and call a closure per step | 2765 | 2834 | | |
| `hof` | `map`, `filter`, `fold` | 290 | 762 | | |
| `hof_nursery` | the same in a `parallel` block | 307 | 779 | | |
| `hook_dispatch` | `==` and set inserts through user hooks | 268 | 309 | | |
| `defer` | `defer` per step | 711 | 751 | | |
| `print_loop` | 600k prints to `/dev/null` | 575 | 603 | | |
| `buffered_write` | writes to an `io.BufWriter` | 1166 | 1538 | | |
| `many_list` | 2M small lists kept alive | 522 | 761 | | |
| `many_map` | a map of 1M structs | 337 | 513 | | |
| `many_struct` | 2M structs kept alive | 443 | 669 | | |

### Peak memory against Go

MB, median of 3, same day and commit, `benches/maxrss.py`. An empty Chezzi program takes 23.5 MB.

| bench | Go | Chezzi |
|---|---:|---:|
| `empty` | 8.9 | 23.5 |
| `loop` | 8.9 | 27.3 |
| `struct` | 8.9 | 27.6 |
| `fib` | 8.9 | 27.1 |
| `list` | 42.1 | 47.7 |
| `map` | 9.9 | 44.6 |
| `many_struct` | 69.8 | 134.6 |
| `many_map` | 72.3 | 119.4 |
| `many_list` | 181.4 | 213.0 |

### Compile threshold

A proto is compiled after 1000 entries plus loop back-edges (`DEFAULT_HOT`, `src/vm/jit_heat.rs`), times its length over 8
ops. The table chose 1000: user CPU ms, 2026-12-25, one binary with `CHEZZI_JIT_HOT` set, before the length factor.

| program | JIT off | 200 | **1000** | 2000 | 5000 |
|---|---:|---:|---:|---:|---:|
| 100 functions, one call each | 39 | 36 | **36** | | 36 |
| 100 functions, 500 calls each | 56 | 113 | **63** | 57 | 53 |
| 100 functions, 3000 calls each | 164 | 130 | **159** | 172 | 212 |
| 20 functions, 20k calls each | 184 | 85 | **91** | 98 | 103 |
| 100 functions, one 500-step loop each | 43 | 114 | **50** | 44 | 44 |
| 100 functions, one 3000-step loop each | 73 | 113 | **138** | 153 | 77 |
| 20 functions, one 20k-step loop each | 78 | 55 | **55** | 55 | 65 |

Over these rows but the first, 1000 runs the fewest instructions. Each threshold has a band just above it where a compile does
not pay back: about 0.7 ms per function. The length factor is for long bodies: a module body of 3000 lines with one 3000-step loop
took 1410 ms without it, 108 ms with it, and 106 ms with the JIT off.

Two limits keep the compile time down: a function has at most 1000 facts (`MAX_FACTS`; without it one program compiled 20
times slower), and `MAX_BUILT` (`src/vm/jit_virtual.rs`; without it another took about 10 times as long).

### What a cycle table says

Hand-made Cranelift twins of three loops, cycles per step, 2026-12-27. They say where the time goes:

| loop | no tag tests | each write stores the slot (built) | also no overflow test | also no loop check |
|---|---:|---:|---:|---:|
| `loop` | 11.2 | 13.2 | 6.2 | 2.0 |
| `primes` | 50.2 | 50.7 | 43.6 | 29.5 |
| `float` | 24.1 | 37.3 | 24.1 | 18.0 |

## Accepted costs

| cost | size |
|---|---|
| The JIT in the default build | the binary grew from 17.6 to 24.0 MB (2026-12-08); `--no-default-features` is the small build |
| `xs += ys` on a `List` builds a new list | 20,000 appends: 0.67 s, against 0.008 s for `push` |
| a loop over a `Range` value, not the literal `a..b` | 5M steps: 1.76 s, against 0.05 s for the literal (interpreter: 1.63 s against 0.43 s) |
| a channel hand-off at one worker goes through the runner gate | `rendezvous_pingpong` 1.10× pinned, 1.22× not pinned (limit 1.3×); `primes_parallel` 1.05× |
| code placement of the dispatch loop, after every wait parks | +1.0% to +1.6% instructions on 13 benches (owner, 2026-11-20) |
| a map or set entry has its number, 8 bytes, so that a remove is fast | a collection that walks a big map runs about 14% more instructions |
| a deep `derive()` chain in `std.cancel` | `cancelled()` is quadratic in depth: 0.53 µs at 0, 178 µs at 100, 2360 µs at 400 |
| `Executor` in plain Chezzi | about 60k instructions per submit and `get()`; a pool with real work is within 2% |
| a type that lists `Schema` runs its members as Chezzi code | `json.decode[T]` 27.8 µs, against 4.2 µs for a plain struct |
| a native `json.parse` has no safepoint | a 10 MB document holds its worker, and any collection, for 0.3 s |
| `print(1)` with a std import | see "Startup cost of std imports" in [`PROGRESS.md`](../../PROGRESS.md) |
| a new key in a map is searched twice, inline and by the helper | `many_map` +2.6% instructions, `map_str` +1.6%; a loop of `k in m` with `str` keys that are not there +7% (2026-12-30) |
| a type with its own `index`, read as `r[i]` in a small body | the body leaves compiled code each time: +7% in a function, +22% in a method |
| a position table on a non-ASCII string of 256 bytes or more | building one costs 17-19% more; `s[i]` is then constant time |
| an `!x` whose `x` is a `str` that other code can hold (`!MSG`, `!s[0]`) copies it, so that each raise has its own `origin()` | 3M raises: +70% cycles, about 90 ns each. `!"text"` and `!"a {x}"` make no copy (2026-12-30) |
| a loop with a `recover` in its body | +4% cycles: it goes back into compiled code at each step |

## What the measurements ruled out

- Smaller GC step: `MIN_GC_THRESHOLD` of 4,096 or 65,536 (now 256) cut the collections by up to 250× and left the GC time
  flat. The cost follows the garbage swept.
- A later collection: a program that leaves files unclosed ran out of file descriptors.
- NaN-boxing: blocked by the 64-bit int. The value word uses a pointer tag: ints to ±2^62 and most floats are inline
  ([`jit-abi.md`](../design/jit-abi.md) §5).
- Checks on a call's hit path: 0.4% of `fib`. The rest is the frame.
- Go's spin cap in the scheduler: no gain (0.333 s against 0.329 s, n=10). Waking a spinner on each hand-off made
  `rendezvous_pingpong` 2.36× and `send_one_channel` 1.70× slower.
- A direct guard hand-off: one thread switch per contended update.
- A larger hand-over quantum at one worker (64 slices): 2.24 s against 1.52 s.
- The `CHEZZI_HEAP_STATS=1 peak_live_bytes` probe for memory: it does not count off-heap capacity or the stacks. Use RSS.
