"""Choosing a branch to review, and getting onto it.

`start` and `transfer` both ask which branch, out of everything local and
everything just fetched, and both end up switching to one that may only exist
on a remote so far. Everything here but `switch_to` writes nothing, so a
question cancelled part way leaves the repository as it was.
"""

import functools
import subprocess
import sys

from .errors import Refused
from .gitcmd import GIT, Objects, Refs, environment, git, run
from .pick import Row
from .state import Repo, named, short
from .timing import timed


def remote_of(branch: str, refs: Refs | None = None) -> str | None:
    """The remote a local branch tracks, or None. "." is a local upstream."""
    upstream = refs.full(f"{short(branch)}@{{upstream}}") if refs else ""
    if upstream.startswith("refs/remotes/"):
        return next((r for r in remotes() if upstream.startswith(f"refs/remotes/{r}/")), None)
    found = git("config", f"branch.{short(branch)}.remote", check=False)
    return found if found and found != "." else None


@functools.cache
def remotes() -> list[str]:
    # Longest first, so `bottle/rebase` is found before a remote called `bottle`.
    # Asked once a command: nothing curate does adds or removes a remote.
    return sorted(git("remote").split(), key=len, reverse=True)


def fetch(which: list[str] | None) -> None:
    args = ["fetch", "--all"] if which is None else ["fetch", "--multiple", *which]
    sys.stdout.flush()
    with timed(["git", *args]):
        code = subprocess.run([GIT, *args], env=environment()).returncode
    if code != 0:
        # Offline is no reason not to use what is already here.
        print(f"curate: `git {' '.join(args)}` failed; carrying on with what "
              f"was already fetched.", file=sys.stderr)


def branch_name(ref: str, known: list[str] | None = None) -> str:
    """A ref as the branch it is, without refs/heads/ or the remote's name.
    `known` is `remotes()`, for a caller naming many refs: a git apiece adds
    up to half a minute across every branch fetched from a busy remote."""
    if ref.startswith("refs/heads/"):
        return ref[len("refs/heads/"):]
    rest = ref[len("refs/remotes/"):]
    remote = next((r for r in (remotes() if known is None else known)
                   if rest.startswith(f"{r}/")), None)
    return rest[len(remote) + 1:] if remote else rest


def branches(*prefixes: str, skip: set[str]) -> list[Row]:
    """The branches under `prefixes`, newest first, as rows to choose from."""
    # Unstripped: str.strip() counts \x1f as whitespace, and would eat an
    # empty field at either end of the output.
    out = run(["for-each-ref", "--sort=-committerdate",
               "--format=%(symref)%1f%(refname)%1f%(refname:short)%1f"
               "%(committerdate:relative)%1f%(subject)", *prefixes]).stdout
    rows = []
    for line in out.splitlines():
        symref, ref, name, when, subject = line.split("\x1f")
        if symref or ref in skip:
            continue
        rows.append(Row([name, when, subject], value=ref))
    return rows


def upstreams() -> dict[str, str]:
    """Each local branch's upstream, as a full ref ("" for none): one git for
    every branch, as a listing of hundreds wants."""
    out = run(["for-each-ref", "--format=%(refname)%1f%(upstream)", "refs/heads/"]).stdout
    return dict(line.split("\x1f") for line in out.splitlines())


def same_branch(local: str, ref: str, upstream: str) -> bool:
    """Whether `local`, whose upstream is `upstream`, is the branch `ref` is,
    a remote branch of the same name: it tracks it, or, tracking no remote's,
    one has the other's commits. A local branch tracking another remote's
    branch of that name is another branch, whose name `ref` only shares."""
    if upstream.startswith("refs/remotes/"):
        return upstream == ref
    return git_ok("merge-base", "--is-ancestor", local, ref) or \
        git_ok("merge-base", "--is-ancestor", ref, local)


def to_review(repo: Repo) -> list[Row]:
    """Every branch there is to review, newest first, as rows to choose from.

    Local and remote together, because which one has the work is exactly what
    you do not want to have to know. A remote branch you already have locally
    is the local one, so it is listed once; the clean lines are not work to
    review, and are not listed at all. A remote branch whose name a local
    branch has, but is another branch -- each of two remotes' `genie/notes-1`
    -- is listed, with the name it's read as here (`local_for`): hidden, it
    would be work there is no way to see.
    """
    skip = repo.clean_lines()
    rows = branches("refs/heads/", "refs/remotes/", skip=skip)
    known = remotes()
    tracked = upstreams()
    local = {branch_name(r.value) for r in rows
             if r.value and r.value.startswith("refs/heads/")}
    # A clean line pushed somewhere is still a clean line.
    clean = {branch_name(c, known) for c in skip}
    reviewed = {s.working for s in repo.sessions()}
    head = repo.head
    kept = []
    for row in rows:
        assert row.value is not None
        if row.value.startswith("refs/remotes/"):
            name = branch_name(row.value, known)
            if name in clean:
                continue
            if name in local:
                mine = f"refs/heads/{name}"
                if same_branch(mine, row.value, tracked.get(mine, "")):
                    continue
                aside = f"refs/heads/{name}@{remote_in(row.value, known)}"
                if tracked.get(aside) == row.value:
                    continue
                row.tag = f"as {short(aside)}"
                kept.append(row)
                continue
        if row.value == head:
            row.tag = "current"
        elif row.value in reviewed:
            row.tag = "has a review"
        kept.append(row)
    return kept


def local_for(ref: str, objects: Objects, again: str | None = None) -> tuple[str, str]:
    """The local branch for a chosen ref, and the commit it should be at.
    `again`, if there is one, is the command that takes the branch, to run
    once a refusal is sorted out.

    Makes nothing: what it says is only done once every question is answered.
    """
    if ref.startswith("refs/heads/"):
        return ref, ref
    known = remotes()
    remote = remote_in(ref, known)
    if remote is None:
        raise Refused(f"{ref} is not on any remote")
    local = f"refs/heads/{branch_name(ref, known)}"
    tracked = upstreams()
    if elsewhere(local, ref, tracked):
        # Another remote's branch of that name has it here, so this one is read
        # as its name with `@<remote>` after it: the name left as it is, so
        # nothing about how branches are named need be assumed.
        local = f"{local}@{remote}"
        if elsewhere(local, ref, tracked):
            raise Refused(f"{named(local)} here is {named(tracked[local])}, not {named(ref)}. "
                          f"Rename it, then read {named(ref)} again.")
    mine = objects.rev(local)
    if mine is None or git_ok("merge-base", "--is-ancestor", local, ref):
        return local, ref                         # created, or fast-forwarded
    if git_ok("merge-base", "--is-ancestor", ref, local):
        return local, local                       # yours is ahead: keep it
    then = f", then `{again} {short(local)}`" if again else ""
    raise Refused(f"{named(local)} and {named(ref)} have diverged. "
                  f"Sort that out first{then}.")


def remote_in(ref: str, known: list[str]) -> str | None:
    """The remote a remote branch is on: the longest name that fits."""
    rest = ref[len("refs/remotes/"):]
    return next((r for r in known if rest.startswith(f"{r}/")), None)


def elsewhere(local: str, ref: str, tracked: dict[str, str]) -> bool:
    """Whether the local branch `local` is there, tracking another remote
    branch than `ref`."""
    upstream = tracked.get(local, "")
    return upstream.startswith("refs/remotes/") and upstream != ref


def git_ok(*args: str) -> bool:
    return run(list(args)).returncode == 0


def track(local: str, chosen: str) -> None:
    """Make `chosen`, a remote branch, the upstream of `local`.

    By hand rather than `git branch --track`, which refuses outright when one
    remote's name is inside another's -- `bottle` and `bottle/rebase` both map
    refs/remotes/bottle/rebase/* -- calling it ambiguous. Which remote it is
    gets decided the way `branch_name` decides it: the longest that matches.
    """
    if not chosen.startswith("refs/remotes/"):
        return
    rest = chosen[len("refs/remotes/"):]
    remote = next((r for r in remotes() if rest.startswith(f"{r}/")), None)
    if remote is None:
        return
    name = short(local)
    git("config", f"branch.{name}.remote", remote)
    git("config", f"branch.{name}.merge", f"refs/heads/{rest[len(remote) + 1:]}")


def switch_to(local: str, chosen: str, tip: str, objects: Objects) -> None:
    """Make `local` what `local_for` said, and check it out.

    Refused if git will not switch, with the branch put back as it was: made
    if it was not there, moved back if it was fast-forwarded.
    """
    before = objects.rev(local)
    if before is None:
        git("branch", "--no-track", short(local), chosen)
        track(local, chosen)
    elif tip != local:
        git("update-ref", local, tip)             # fast-forward, checked by local_for
    switched = run(["switch", short(local)])
    if switched.returncode == 0:
        return
    if before is None:
        git("branch", "-D", short(local))
    elif tip != local:
        git("update-ref", local, before)
    raise Refused(f"git switch {short(local)} failed: {switched.stderr.strip()}")
