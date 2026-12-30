# Examples

Programs to read and run. Start with [`hello.chz`](hello.chz):

```sh
chezzi run examples/hello.chz
```

| Folder | What it shows |
|---|---|
| [`basics/`](basics/) | one language feature per file: tuples, `match`, generics, closures, `defer`, `recover`, generators |
| [`programs/`](programs/) | small complete programs: a word counter, a binary tree, an expression evaluator, an account ledger |
| [`concurrency/`](concurrency/) | `parallel` and `spawn`, channels and `wait`, `Shared`, `Executor`, cancellation, a TCP echo server |
| [`stdlib/`](stdlib/) | std modules: JSON, regex, flags, logging, dates, collections, HTTP |
| [`ffi/`](ffi/) | C functions, C structs and C callbacks |

A file with a `.expected` file next to it prints exactly that text, and `tests/examples_golden.rs`
checks it. That runner skips a file without one, such as a program that uses the network or a timer.

A program that only pins behaviour goes in [`tests/golden/`](../tests/golden/), not here.
