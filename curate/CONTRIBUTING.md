# Contributing

## Running the tests

```sh
python3 -m unittest discover -s tests -t . -v            # all of them
python3 -m unittest tests.test_git_assumptions -v        # the git ones alone
python3 -m unittest tests.test_fixup -v                  # one file's worth
python3 -m tests.parallel                                # all of them, one process a core
python3 -m tests.parallel -j 4 tests.test_fixup          # some of them, on four
```

`tests.parallel` is several times faster, because a test spends nearly all its
time waiting on the git and curate processes it starts. It is safe because each
test touches only the throwaway repository it makes; keep it that way. A test
that wants a shared file, a class- or module-level fixture, or a change to its
own process's environment would break the parallel runner.

That runs the `curate` sitting beside the tests. 

To test a copy somewhere else, run:

```sh
CURATE_BIN=/path/to/curate python3 -m unittest discover -s tests -t .
```

A relative path is resolved against your current directory before the tool is
run, because it runs with `cwd` set to a throwaway repository and would
otherwise be looked for in there. If no tool is found
at all, the tests that drive it skip and only `GitAssumptions` runs -- see its
docstring for why those exist.

One file per area, sharing `tests/support.py`: the throwaway-repository harness,
`CurateTestCase`, and how the tool under test is found.

The pty tests need a terminal, because what they test is gated on `isatty`
(and on a `TERM` curses can drive: anywhere else, curate takes flags instead
of asking).
They fork one, kill the child in a `finally`, and cap at twenty seconds, so a
hang fails rather than wedging the suite.

## Conventions

Histories are built with `commit-tree` and `update-index --cacheinfo` rather
than by checking files out, so each test says exactly what it means and never
depends on what happens to be in the working tree.

**Approving is not a verb.** The editor stages, so the tests stage: `git add`
for a whole file, a crafted blob for one hunk. If the tool ever needs its own
approve command, the model has gone wrong.

**File content is bytes, all the way through.** `git()` strips its output,
which is right for an oid and wrong for a file: it silently reindents the first
line and eats trailing blank lines. Use `gitcmd.blob` for content, and
`Repo.git_raw` in the tests. A conflict resolution goes straight onto the clean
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
a git library. Its dependencies are crossterm, for the picker, as folio's is,
`time`, for the log's local timestamps, and libc and signal-hook, for Ctrl-C.

`bin/curate` is the command, a dev shim like `bin/folio`. It builds curate
(`src/`) with `bin/curate-build` when its sources have changed, and runs it.
The shim sets `CURATE_EXECUTABLE` to itself, which is the path the hooks name,
so a hook runs a fresh build too. A distribution's binary leaves it unset, and
names itself.

One module per seam, with the names the Python's had, so the two read side by
side while the tests move over.

The Python package in `curate/curate/` is the curate this replaced. It stays
until the tests are migrated, because some of them import it rather than run
the tool. It's still typed:

```sh
python3 -m mypy --strict .        # from this directory: package and tests
```

`tests/test_types.py` runs that with the suite, and skips it, saying so, when
mypy isn't installed.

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
