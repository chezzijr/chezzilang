# benches/ — Chezzi vs CPython microbenchmarks

A small sweep that measures the Chezzi VM against CPython on the same workload, to track
where the runtime spends time and whether the optimization track (`docs/design/roadmap.md §4`,
roadmap **M19**) is moving the numbers. The baseline lives in **[`docs/contributing/benchmarks.md`](../docs/contributing/benchmarks.md)**.

## Layout

```
benches/
  chz/   one .chz per bench   # fib str primes loop list empty …
  py/    one .py  per bench   # same workload, identical stdout
  run.chz                     # the driver — written in Chezzi, shells out to hyperfine
  sched/ two concurrency shapes, hand-timed, no CPython twin
```

Each `chz/X.chz` and its `py/X.py` twin **print identical stdout** (one result line). That
makes every bench a correctness check too: if the outputs ever diverge, the bench is wrong
before its timing means anything.

| bench   | what it stresses                  | result |
|---------|-----------------------------------|--------|
| `fib`   | recursive calls — fib(30), naive  | `832040` |
| `str`   | f-string + join, 500k parts       | `5888889` |
| `primes`| `while` + `%`, primes below 200k  | `17984` |
| `loop`  | int add, 20M iterations           | `199999990000000` |
| `list`  | push + sum, 2M elements           | `1999999000000` |
| `map`   | int-keyed map, 200k insert + 1M lookup | `199999000000` |
| `map_str` | string-keyed map, 1M get-then-increment | `1000000` |
| `map_remove` | fill a map with 200k ints, remove them oldest first, 5 rounds | `99999500000` |
| `map_methods` | `insert`, `contains`, `in`, `get`, `remove` on a map of 1000 ints, 1000 rounds | `501500000` |
| `set` | `insert`, `contains`, `in`, `remove` on a set of 1000 ints, 1000 rounds | `3000000` |
| `for_range` | sieve below 2M with `for i in a..b` | `148933` |
| `float` | float add and multiply, 3M steps | `true` |
| `str_scan` | `for c in s`, 2.6M characters   | `240000` |
| `toplevel` | loop over globals at module top level, 5M steps | `14999995` |
| `mixed_ops` | `and`, `not`, `&`, `-x`, item and field `+=`, tuple, closure, method | `375003999963` |
| `recurse` | int recursion 900 deep, float recursion 100 deep, 1.8M calls | `900000`, `true` |
| `live_list` | one struct per step beside a live 400k list: garbage collector pacing | `79999800000` |
| `virtual_obj` | an option, struct or tuple that is only read where it was made, 8 loops of 1M steps | `1500040500000` |
| `option_fn` | a small function or method that returns `T?` or `T!`, read at once, 5 loops of 1M steps | `2000001000000` |
| `empty` | startup — empty program           | (no output) |

> `primes` here is the **sequential** single-task variant. The spawned/parallel version
> lives at `examples/primes_parallel.chz` (it's a golden test) — don't conflate them.

## Running

```sh
cargo run -- run benches/run.chz
```

`run.chz` builds the release binary (`cargo build --release`), then runs each pair under
[`hyperfine`](https://github.com/sharkdp/hyperfine) (`--warmup 2 -N`). It needs `hyperfine`
and `python3` on `PATH`. Per-bench markdown tables are exported to `benches/last-*.md`
(gitignored) — copy the figures into `docs/contributing/benchmarks.md` when refreshing the baseline.

To check a single pair by hand:

```sh
diff <(./target/release/chezzi run benches/chz/loop.chz) <(python3 benches/py/loop.py)
```

## Memory baseline (Go vs Chezzi)

`go/` holds Go twins of the memory-relevant benches; `maxrss.py` measures peak process RSS
(`os.wait4` ru_maxrss, median of N — `RUNS=3` default). Reproduce:

```sh
for b in empty loop list map struct fib; do go build -o /tmp/$b go/$b.go; done
RUNS=3 python3 maxrss.py /tmp/map                        # Go
RUNS=3 python3 maxrss.py ./target/release/chezzi run chz/map.chz   # Chezzi
```

RSS is the honest number — the internal `CHEZZI_HEAP_STATS=1 peak_live_bytes` probe
under-measures (ignores off-heap `Vec`/`HashMap` capacity). Baseline table + reading:
`docs/contributing/benchmarks.md` → "Memory baseline — Go vs Chezzi".

## Scheduler ancestor references (Go / Rust / Python vs `--threads`)

`go/nursery_fanout.go`, `rust/nursery_fanout.rs`, `py/nursery_fanout.py` are twins of
`examples/primes_parallel.chz` (4-task CPU fan-out), each taking a worker-count argument
(`GOMAXPROCS` env for Go, argv N for Rust, `max_workers` argv for Python) so a sweep lines up
against `chezzi run --threads=N`. Used to check the M:N scheduler's idle-worker policy
(`docs/contributing/gaps.md` W8-7/W8-8) against the owning ancestors instead of reasoning about it — see
`docs/contributing/benchmarks.md` → "W8-7 / W8-8 idle-worker-policy fix".

## Scheduler cost shapes (`sched/`, no CPython twin)

`sched/send_one_channel.chz` and `sched/deep_nurseries.chz` (TICKET-099) measure the two shapes
where a run-wide send-wake walk (`MnSched::wake_run_wide`) is most likely to cost: paying the walk
once per send on a single channel, and a long registry (one live sched per nursery-nesting level).
`tests/bench_coverage.rs` and `tests/difftest.rs` only scan `benches/chz/` + `benches/py/` by name,
so `sched/` sits outside both gates and outside `run.chz`'s driver list — CPython has no nursery, so
neither fixture has a twin to pair with. Time by hand (see `docs/contributing/benchmarks.md`'s TICKET-099 section):

```sh
CHEZZI_THREADS=4 ./target/release/chezzi run benches/sched/send_one_channel.chz  # 19999900000
CHEZZI_THREADS=4 ./target/release/chezzi run benches/sched/deep_nurseries.chz    # 4999950000
```

## Notes

- **Ratios, not absolutes.** Wall-clock depends on the machine; the chezzi-÷-python ratio
  is the portable signal. Re-stamp the machine + tool versions when you update the table.
- `run.chz` is itself a dogfood test of `std.process`, string interpolation, and `match`
  on `Result` — if the driver can't drive a real toolchain, that's a finding.
