## 9c. Testing — `assert`, `test`, `chezzi test`

Chezzi has a built-in test facility in three pieces.

**`assert`** is a statement that faults with its source line when its condition is false:

```chezzi fragment
assert x == 1                       # bare form
assert even_sum(10) == 20, "0..10"  # with a custom message
```

- `cond` must be `bool` and the optional `msg` must be `str` (checker-enforced). `msg` is evaluated
  only on failure.
- A passing assert does nothing. A failing one faults like any runtime error, with the line shown in
  `chezzi run` and in the test report.
- The message shows the values that the condition had:

  | condition | `assertion failed: …` |
  |---|---|
  | `n == 4` (also `!=`, `<`, `<=`, `>`, `>=`) | `3 == 4` |
  | `n == 4, "size"` | `size (3 == 4)` |
  | `4 in xs` | `4 in [1, 2, 3]` |
  | `not (1 in xs)` | `not (1 in [1, 2, 3])` |
  | `n == 3 and 4 in xs` | `4 in [1, 2, 3]`: the first part that is false |
  | `n == 1 or n == 2` | `3 == 1 or 3 == 2` |
  | `not (n == 3 or n == 4)` | `not (3 == 3)`: the part that decided |
  | `xs.contains(4)` | `[1, 2, 3].contains(4)` |
  | `is_even(n)` | `is_even(3)` |
  | `xs.any(fn(x): x > 9)` | `[1, 2, 3].any(fn(x): x > 9)`: a lambda is shown as written |
  | `ok`, `user.admin`, `1 < n < 3`, and any other form | the condition as written: `ok` |
  | `ok, "not ready"` | `not ready`: a text with no value is left out beside a message |

- A value is cut after 200 characters, with `…` at the end, and so is a condition as written. The operands
  of a comparison that is the whole condition are not cut.
- Each part of the condition runs once and in the usual order. A receiver or an argument that the call changes is
  shown as it is after the call.
- The text runs each value's `str` hook. A fault in a hook drops the text (`assertion failed: <msg>`, still a
  failure), while a cancel or a `--timeout` that lands in a hook ends the test with its own error. A hook that
  waits parks its task, as any wait does.
- In a macro, code that came through a `$` hole has no text of its own, except a name; its values are shown.
- `assert` works anywhere, not only in tests.

**`test "name" { }`** is a test. At the top level of a file its name is a plain string. A test can hold
other tests, directly in its body, also inside an `if`, a `for` or a `match` there. A nested name may
hold `{x}`:

```chezzi
import cleanup, skip from std.testing

fn fresh_db() -> List[str] {
    db := ["bob"]
    cleanup(fn(): print("closed"))
    return db
}

test "users" {
    db := fresh_db()
    test "finds a user" { assert "bob" in db }
    parallel {
        for id in [1, 2, 3] {
            test "user {id}" { assert id != 2, "wrong id" }
        }
    }
    test "backup" { skip("needs docker") }
}
```

```
FAIL users (users_test.chz) 1 nested test did not pass
    closed
  PASS finds a user (users_test.chz)
  PASS user 1 (users_test.chz)
  FAIL user 2 (users_test.chz:14:32) assertion failed: wrong id (2 != 2)
  PASS user 3 (users_test.chz)
  SKIP backup (users_test.chz) needs docker

6 test(s): 3 passed, 2 failed, 0 errored, 1 skipped
```

- **Setup is a function.** It makes what the test needs and registers its own `cleanup`. There are no
  suite structs and no hooks such as `before_each`.
- **A nested test runs where it stands.** It reads and changes the variables around it. A failed
  `assert` or a fault ends that test alone: the body around it goes on, and at its end the outer test
  is `FAIL` with the count of nested tests that did not pass. A test has no caller, so `?` is a compile
  error in its body: write `.unwrap()`.
- **Tests directly in a `parallel` block run at the same time**, also in a `for`, `if` or `match`
  there. The block ends when every test in it has ended, and a failed test does not affect the others.
  The report has the order of the source, each test with its own output. A `test` inside `spawn { }` is a
  compile error, and so is a `parallel` with tests at the top level of a file.
- **Names.** The same name twice at one level is a compile error. For a name built at run time the
  second test fails and says why. A filter and `--errors=json` join the names: `users > user 2`.
- `std.testing` has `cleanup(f)`, `skip(reason)` and `make_temp_dir()`:
  - `cleanup(f)` runs `f` when the test ends, however it ended, after the test's own `defer`s. The last
    registered one runs first. A cleanup that faults fails the test: `cleanup failed: …`.
  - `skip(reason)` ends the test as `SKIP`. A skipped test does not fail the run.
    In a `defer` of a test that already failed, `skip` changes nothing: the failure stays.
  - Both act on the test whose body calls them, directly or through a function. A task belongs to the
    test that spawned it. Outside a test both fault.
- `test fn` and `test` in a `struct` or an `enum` are compile errors.

**`chezzi test [path]`** runs every test in `*_test.chz` files.

- `path` defaults to the current directory. A `*_test.chz` file runs that file; a directory is walked
  recursively.
- **Files run at the same time**, up to `--jobs=N` of them. The default is half of the cores, at most 16.
  Each file has a process of its own, so it cannot change the environment, the current directory or the
  workers of another; two files that use one port or one path outside the test still collide. With
  `--jobs=1`, or for a single file, the files run one after the other in the `chezzi test` process.
  - The report is the same for every N: the files in path order, printed when the last one has ended.
  - A file whose process dies (a crash in C code, a signal) is an `ERROR` of that file, which names the
    signal or the exit status. The other files go on.
  - `--fail-fast` reports up to the first file, in path order, with a test that did not pass, and ends the
    files after it. An ended file stops its running test as `os.exit` does (no `defer`s), runs
    its cleanups, and is killed after 2 seconds. The same happens when `chezzi test` itself is killed. A
    signal to the whole process group, as Ctrl-C in a terminal, ends every process at once.
- One failed test does not stop the rest. The report is `PASS/FAIL name (file:line:col) msg` with
  nested tests indented below their outer test, plus a summary; the exit code is non-zero if a test failed.
  A test's first fault is its verdict; each later fault is listed under it, once, as
  `  also <STATUS> (file:line:col) msg` with its frames (a cleanup that fails after the body
  did, a daemon that faults after the test failed), and `--errors=json` lists them in the test's
  `"also"` array. The counts stay one per test. The rule per source:
  [05-blocking-tasks.md](../concurrency/05-blocking-tasks.md#daemons-under-chezzi-test).
  A test that does not pass (`FAIL`, `ERROR`, `TIMED-OUT`, `OVER-MEMORY`) shows its captured stdout
  indented under its line and its stderr on fd 2, as `cargo test` does; `--show-output` also shows
  a passing test's output. Output from the module's top level goes with the first test that runs after
  it, as pytest does; when the top level fails, it goes on the file's `ERROR` line.
  A test cut by `--timeout` or `--max-heap` has its open `parallel` tasks and its daemons (a pool's
  workers included) stopped and joined before the next test starts, so their `defer`s run and a later test
  never sees them. A task inside a blocking host call delays the next test until that call returns.
- `--filter text` (`-k text`) runs the tests whose joined name has `text` in it, and the tests around them.
- `--timeout` counts one test alone: its clock stands still while a nested test runs, and a nested
  test that passes it does not stop the others. `--max-heap` counts the whole file, so it ends the top-level test.
  A nested test that ends because the test around it ended is `CANCELLED`.
- Tests run on the M:N scheduler like `chezzi run`; `CHEZZI_THREADS` sets the worker count.
  Each file that runs at the same time has that many.
- A test reads the real process env (`os.env`, `os.environ`), as under `chezzi run`. `os.args()` is
  empty and stdin is at EOF, so a test never waits on the terminal.

The repo's own Chezzi test suite is in `tests/chz/` (`spec/` for language behaviour, `stdlib/` for
modules, `suites/` for nested tests and test grids), separate from `examples/` (demos) and `tests/golden/` (programs with a golden output). `cargo test`
runs it through `tests/chz_suite.rs`, and `tests/chezzi_threads_cli.rs` runs it again at
`CHEZZI_THREADS=2`. You can test a fault's message in Chezzi: `r := recover: <expr>` then
`match r { !e { assert e.error().contains(...) } … }`. Only checker diagnostics and engine internals stay in Rust.

## 9b. Program entry — there is no automatic `main`

A program runs **top-to-bottom**. `main` is an ordinary function. Run a file directly and only its
top level runs, so call `main` yourself:

```chezzi
fn main() {
    print("hello")
}

main()        # running this FILE directly needs the call; nothing runs main for you
```

For a **project**, `chezzi.toml`'s `[project] entrypoint` sets what a bare `chezzi run` executes: a
dotted module path, with an optional **`:function`** suffix:

```toml
[project]
entrypoint = "src.main:main"   # run src/main.chz's top-level, then call its `main`
# entrypoint = "src.main"      # (no :function) run src/main.chz's top-level only — call main yourself
```

- With `:function`, a bare `chezzi run` runs the module's top level and then calls that function, so
  the source needs no trailing call. Change the manifest to run another function.
- The function part is one name; a second `:` or a `.` is a manifest error naming `chezzi.toml`.
- A function name the entry module never binds (no top-level `fn`, `let` or import) is rejected by
  `chezzi check` and bare `chezzi run` before any code runs, with an error naming `chezzi.toml`. A name
  bound to a non-function is a runtime error.
- Without the suffix, the top level runs and nothing is called.
- `chezzi run src/main.chz` (an explicit file) always runs the top level only.

**`chezzi init [dir]`** creates a new project (`dir` defaults to the current directory and is created
if missing): a `chezzi.toml`, `src/main.chz` (a `fn main()` with no trailing call, since the
entrypoint is `"src.main:main"`), and an example `src/main_test.chz` with two tests.
It never overwrites a file that is already there.

- An existing `chezzi.toml` stops it: nothing is written, exit 1.
- An existing `src/main.chz` or `src/main_test.chz` is kept and reported as `kept`; only missing files
  are written (exit 0), as `cargo init` and `go mod init` do.
- The manifest is a root marker and a parsed file: the toolchain reads its `[project]` keys (`name`,
  `version`, `entrypoint`). The reader takes `[section]` headers, `key = "value"` string pairs and `#`
  comments. An empty `chezzi.toml` is a valid root marker with no entrypoint.

> **Program arguments follow a `--` terminator** (as `cargo run -- --dir x`; `go run` forwards the
> `--` itself):
>
> ```
> $ chezzi run -- --dir logs   # entrypoint sees std.os.args() == ['--dir', 'logs']
> ```
>
> The `--` is consumed. The file form takes it too (`chezzi run src/main.chz -- --dir logs`). Only the
> first `--` in terminator position (after `run`/its flags or the path) is consumed; a later `--`
> reaches `std.os.args()` (`chezzi run f.chz a -- b` → `['a', '--', 'b']`, as `go run`, `python` and
> `cargo run -- a -- b` do).
