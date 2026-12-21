# Contributing

## Running the tests

```sh
cargo test -p curate                          # all of them
cargo test -p curate --test git_assumptions   # the git ones alone
cargo test -p curate --test fixup             # one file's worth
cargo test -p curate --bin curate             # the unit tests alone
```

They run in parallel, as cargo's tests do. That's safe because each test touches only the
throwaway repository it makes, so keep it that way. A test that wants a shared file, or a
change to its own process's environment or signals, would break that.

They run the curate cargo built for them, never one on PATH. A test that silently exercises
whatever curate you happen to have installed proves nothing about the one you're changing.

Tests that run curate as a person would are integration tests, one file per area in `tests/`,
sharing `tests/harness`: the throwaway-repository `Repo`, `Case`, which is a repository ready
to review, and running things with a timeout. Tests that need curate's internals, such as the
picker's keys or `Refs`, are unit tests beside the code. Prefer an integration test where the
behavior shows from outside, since it tests what people see and survives a change in how it's
done.

The terminal tests need one, because what they test is gated on `isatty`. They open a pty, run
curate on it, kill it when they're done, and cap at twenty seconds, so a hang fails rather than
wedging the suite.

## Conventions

Histories are built with `commit-tree` and `update-index --cacheinfo` rather
than by checking files out, so each test says exactly what it means and never
depends on what happens to be in the working tree.

**Approving is not a verb.** The editor stages, so the tests stage: `git add`
for a whole file, a crafted blob for one hunk. If the tool ever needs its own
approve command, the model has gone wrong.

**File content is bytes, all the way through.** `git()` trims its output,
which is right for an oid and wrong for a file: it silently reindents the first
line and eats trailing blank lines. Use `Objects::contents` for content, and
`Repo::git_raw` in the tests. A conflict resolution goes straight onto the clean
line, so a strip there is a commit that does not say what you resolved.

**A test that resolves a conflict configures a merge tool** (`use_merge_tool`)
and asserts on the content that lands. Without one `curate resolve` has nothing
to run, so a test that calls it and then `--continue` is testing that curate
gives up, which is not the same claim and used to pass while markers went onto
the clean line.

Several tests assert on `mtimes()` rather than on file contents. That is
deliberate: "the working tree was restored afterwards" and "the working tree
was never touched" are different claims, and the second one is the design.

## How it is built

**Rust, in the workspace, with git as a subprocess.** Every operation is a call
to git plumbing. There is no numerical work and no concurrency, and no need for
a git library. Its dependencies are crossterm, for the picker, as bottle's is,
`time`, for the log's local timestamps, and libc and signal-hook, for Ctrl-C.

`bin/curate` is the command, a dev shim like `bin/bottle`. It builds curate
(`src/`) with `libexec/curate-build` when its sources have changed, and runs it.
The shim sets `CURATE_EXECUTABLE` to itself, which is the path the hooks name,
so a hook runs a fresh build too. A distribution's binary leaves it unset, and
names itself.

One module per seam, listed with what each is for in `src/main.rs`.

Do not use a git binding (git2, gix). The whole design rests on precise
control of index files, `GIT_INDEX_FILE` and `merge-tree` semantics; a binding
puts a layer between you and exactly the things you care about, and adds a
compiled dependency for no benefit.

The commands it leans on, and why: `write-tree` and `read-tree` move trees in
and out of an index, `update-index --cacheinfo` sets one entry with no file on
disk, `merge-tree --write-tree` does a three-way merge entirely in the object
database (which is what lets `fixup` work without a checkout), `commit-tree`
makes a commit and touches nothing else, and `symbolic-ref` is the whole of a
mode switch. Two porcelain commands appear deliberately: `git add -p`, which
the editor usually does instead, and `git commit` in read mode, which is the
editor's commit button and is correct because HEAD is the clean line.

## Versions

`VERSION` is the tool. `STATE_VERSION` is the layout under `.git/curate`,
stamped in `.git/curate/version`. Bump it when that layout changes
incompatibly: a curate that finds a higher number refuses rather than reading
state it half understands. `curate --version` prints both.
