## 9c. Testing — `assert`, `test`, `chezzi test`

### `assert`

`assert` is a statement that faults when its condition is false. It works anywhere, not only in tests.

```chezzi fragment
assert x == 1                       # bare form
assert even_sum(10) == 20, "0..10"  # with a message
```

- The condition is a `bool`. The message is a `str`, evaluated only on failure.
- The error has the source line and shows the values in the condition:

  | condition | `assertion failed: …` |
  |---|---|
  | `n == 4` (also `!=`, `<`, `<=`, `>`, `>=`) | `3 == 4` |
  | `n == 4, "size"` | `size (3 == 4)` |
  | `4 in xs` | `4 in [1, 2, 3]` |
  | `not (1 in xs)` | `not (1 in [1, 2, 3])` |
  | `n == 3 and 4 in xs` | `4 in [1, 2, 3]`: the first false part |
  | `n == 1 or n == 2` | `3 == 1 or 3 == 2` |
  | `not (n == 3 or n == 4)` | `not (3 == 3)`: the part that decided |
  | `xs.contains(4)`, `is_even(n)` | `[1, 2, 3].contains(4)`, `is_even(3)` |
  | `xs.any(fn(x): x > 9)` | `[1, 2, 3].any(fn(x): x > 9)`: a lambda as written |
  | `ok`, `user.admin`, `1 < n < 3`, any other form | the condition as written: `ok` |
  | `ok, "not ready"` | `not ready`: no text without values beside a message |

- A value, or a condition as written, is cut after 200 characters with `…`. The operands of a comparison that is the whole
  condition are not cut.
- Each part runs once, in the usual order. A receiver or argument that the call changes is shown as it is after the call.
- The text runs the `str` hook of each value, which may wait. If a hook faults, the values are left out
  (`assertion failed: <msg>`). A cancel or a `--timeout` in a hook ends the test with its own error.
- In a macro, code from a `$` hole shows its values but not its text, except a name.

### `test "name" { }`

At the top level of a file, a test's name is a plain string. A test can hold other tests directly in its body, also inside an
`if`, a `for` or a `match` there. A nested name may hold `{x}`:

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

- **Setup is a function** that registers its own `cleanup`. There are no suite structs and no hooks such as `before_each`.
  `test fn`, and a `test` in a `struct` or an `enum`, are compile errors.
- **A nested test runs where it stands** and shares the variables around it. A failed `assert` or a fault ends only that test.
  The outer body goes on, and the outer test is then `FAIL`, with the number of nested tests that did not pass.
- **`?` is a compile error in a test body**, because a test has no caller. Write `.unwrap()`.
- **Tests directly in a `parallel` block run at the same time**, also in a `for`, `if` or `match` there. The block ends when all
  of them have ended; a failed one does not affect the others. The report keeps the order of the source, each test with its own
  output. A `test` in `spawn { }`, and a `parallel` with tests at the top level of a file, are compile errors.
- **The same name twice at one level** is a compile error. For names built at run time the second test fails and says why. A
  filter and `--errors=json` join names: `users > user 2`.

`std.testing` has:

- `cleanup(f)`: runs `f` when the test ends, however it ends, after its `defer`s. The last registered runs first. A cleanup that
  faults fails the test: `cleanup failed: …`.
- `skip(reason)`: ends the test as `SKIP`, which does not fail the run. In a `defer` of a test that already failed it does
  nothing.
- `make_temp_dir()`: a new directory that is removed when the test ends.

`cleanup` and `skip` act on the test whose body calls them, directly or through a function, and fault outside a test. A task
belongs to the test that spawned it.

To test a fault's message, write `r: int! = recover: <expr>` and `match` on `!e` with `assert e.error().contains("...")`.

### `chezzi test [path]`

It runs every test in `*_test.chz` files: one file, or a directory with its subdirectories (default: the current one). The
exit code is not zero if a test failed. Flags go before the path:

| Flag | Meaning |
|---|---|
| `--filter text`, `-k text` | only tests whose joined name contains `text`, and the tests around them |
| `--jobs=N` | up to `N` files at the same time (default: half of the cores, at most 16) |
| `--fail-fast` | report up to the first file, in path order, with a test that did not pass, and end the later ones |
| `--timeout=N` | limit in ms for one test. Its clock stands still while a nested test runs, and a nested test over the limit does not stop the others |
| `--max-heap=N` | limit in bytes for the whole file, so it ends the top-level test |
| `--show-output` | show the output of passing tests too |
| `--errors=json` | the report as JSON |

**The report** has a line `PASS/FAIL name (file:line:col) msg` per test and a summary. One failed test does not stop the rest.

- A test that does not pass (`FAIL`, `ERROR`, `TIMED-OUT`, `OVER-MEMORY`) shows its stdout under its line and its stderr on
  fd 2. A nested test that ends because the test around it ended is `CANCELLED`.
- Output from the top level of the file goes with the first test that runs after it, or with the file's `ERROR` line if the top
  level fails.
- A test's first fault is its verdict, and the test counts once. Each later fault is listed under it as
  `  also <STATUS> (file:line:col) msg` with its frames, and in the `"also"` array of `--errors=json`. The rule per source:
  [daemons under `chezzi test`](../concurrency/05-blocking-tasks.md#daemons-under-chezzi-test).
- When `--timeout` or `--max-heap` ends a test, its `parallel` tasks and daemons (also pool workers) stop and run their
  `defer`s before the next test starts. A task in a blocking host call delays the next test until that call returns.

**Each file has its own process**, so it cannot change the environment, the current directory or the workers of another. Two
files that use one port or one path still collide.

- The report is the same for every `N`: the files in path order, printed when the last one has ended.
- With `--jobs=1`, or for one file, the files run one after the other in the `chezzi test` process.
- A file whose process dies (a crash in C code, a signal) is an `ERROR` that names the signal or the exit status. The other
  files go on.
- A file that `--fail-fast` ends stops its test as `os.exit` does (no `defer`s), runs its cleanups, and is killed after 2
  seconds. The same happens when `chezzi test` is killed. A signal to the whole process group, such as Ctrl-C in a terminal,
  ends every process at once.

`CHEZZI_THREADS` sets the worker threads of each file. A test reads the real environment (`os.env`, `os.environ`), but
`os.args()` is empty and stdin is at its end, so a test never waits for the terminal.

## 9b. Program entry — there is no automatic `main`

A program runs from top to bottom. `main` is an ordinary function, so a file that you run must call it:

```chezzi
fn main() {
    print("hello")
}

main()
```

In a **project**, `entrypoint` in [`chezzi.toml`](../spec/02-imports.md#chezzitoml) sets what a bare `chezzi run` runs: a dotted
module path, and an optional **`:function`** to call after the top level:

```toml
[project]
entrypoint = "src.main:main"   # run the top level of src/main.chz, then call its `main`
# entrypoint = "src.main"      # run the top level only
```

- `chezzi run src/main.chz`, with a file, always runs the top level only.
- The function part is one name. A second `:` or a `.` is an error that names `chezzi.toml`.
- A function name that the module does not bind (no top-level `fn`, value or import) is an error of `chezzi check` and of a
  bare `chezzi run`, before any code runs. A name that is not a function is a runtime error.

**`chezzi init [dir]`** makes a project in `dir` (default: the current directory; made if missing): `chezzi.toml`,
`src/main.chz` (a `main` without a call, since the entrypoint is `"src.main:main"`), the example `src/main_test.chz` and a
`.gitignore`. It never overwrites a file that is already there.

- If `chezzi.toml` exists, nothing is written (exit 1).
- An existing `src/main.chz` or `src/main_test.chz` is reported as `kept`; the missing files are written (exit 0).

**Program arguments** go after the file, or after `--`:

```
$ chezzi run -- --dir logs                # std.os.args() == ['--dir', 'logs']
$ chezzi run src/main.chz -- --dir logs   # the same
$ chezzi run f.chz a -- b                 # ['a', '--', 'b']
```

Only a `--` directly after `run` and its flags, or directly after the file, is removed. A later `--` reaches the program.

## 9c. One file to ship — `chezzi build`

```
$ chezzi build                    # in a project: the program that `chezzi run` runs
built hello (30.1 MB)
$ chezzi build app.chz -o tool    # one file, no project needed
$ scp hello server: && ssh server ./hello --port=80
```

The file holds `chezzi` and the source of the program: its modules, its dependencies and its macros. It runs on a Linux
machine without `chezzi` and without the source.

- The name is `-o`, else `[project] name`, else the name of the directory; for `chezzi build app.chz` it is `app`. The file
  goes in the current directory. An older build of that name is replaced, also a damaged one; any other file or directory is an
  error.
- The program is checked first, as `chezzi check` does. An error writes no file.
- Every argument goes to the program (`os.args()`), also `--threads=4` and `--`. `CHEZZI_THREADS` sets the worker threads.
  `CHEZZI_STD` is not read.
- A link to a file or a directory is followed, as `chezzi run` does. One case is an error: a dependency with a link to a file
  outside of it.
- A trace names the files from the project root (`src/main.chz`). A file of a dependency starts with its alias and a
  number: `greet@1/hello.chz`.

Limits:

- **Others can read the source.** It is stored as text and compiled at each start, so a start takes as long as one of
  `chezzi run` without its type check. Keep secrets out of it.
- Linux only, on the same kind of CPU. The glibc of the other machine must be as new as that of the machine that built
  `chezzi`: build on the oldest system that you ship to.
- A package that ships a `.so` in `[libraries]` is refused. An `extern` block for a system library works, when the other
  machine has it.
- The program reads its own file at each start: the user who runs it needs read permission, and `/proc` must be there. After
  `strip` it only says that it is damaged.
- Other files of the project (HTML, images) are not in it.
