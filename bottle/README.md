# Bottle

*Threads of work that outlive their sandboxes.*

[Bottle](../README.md) gives an agent a sandbox. Bottle gives it a **thread**:
one line of work in one repo, with a bottle to work in, a lane in the repo for
its commits, and an agent running in the bottle, where closing your terminal
doesn't stop it.

```sh
cd ~/src/foo
bottle configure --feature claude  # once per repo: the agent its threads run
bottle new fix-flaky-test       # a bottle, and a lane for its commits
bottle agent fix-flaky-test     # Claude, in the bottle
                               # ...close the terminal; Claude carries on
bottle agent fix-flaky-test     # back to it
bottle shell fix-flaky-test     # a shell beside it, in a session of its own
git fetch bottle/fix-flaky-test && git switch genie/fix-flaky-test-1
```

Bottle works on the repo you're in. There's nothing to register: the first
bottle command in a repo is enough.

## Threads

A thread's name is lowercase words joined by `-`, unique within its repo. Its
bottle is named `<repo key>-<thread>`, so the same thread name in two repos
never clashes. The repo key is the repo's name and a hash of its path.

- **Its bottle** is made from the repo's spec, with what it's given of its own over it (see `bottle configure`), with
  the repo checked out at `/workspace/<repo>` (`/workspace` itself, for a thread
  made before it could have others beside it). In it, its agent and a shell each run in a
  [shpool](https://github.com/shell-pool/shpool) session of their own, started
  the first time you attach to it. Attaching starts the bottle and the session
  if they've stopped. Closing the terminal only detaches it, and whatever is
  running carries on. shpool passes output straight through, so your terminal's
  own scrollback, mouse wheel and selection work; a reattach replays the
  session's last 10000 lines into that scrollback. A session shpool can no
  longer show (an attach that fails at once) is started again, and its agent
  carries on with its conversation. Claude starts with the `claude` feature's
  channel, so events and other bottles' messages reach its session; Claude Code
  asks you to confirm loading it each time it starts. Detach with Ctrl+Space
  Ctrl+Q, or by closing the terminal. tmux is there too, to start in one.
- **Its agent** is the one of its features that's an agent (see Features), from the
  repo's spec or its own (`bottle configure --feature`). Every repo starts without
  one, and until it has one `bottle agent` says which there are, and makes and
  starts nothing, while `bottle shell` works. A bottle has one at most, so a
  second is refused. bottle ships `claude`.
- **Its lane** is two git namespaces in your repo: one the agent pushes into
  and you read, one you push into and it reads. Neither side's push is ever
  refused for what the other did, so conflicts are always the agent's to
  merge. Your repo sees the lane as one remote, `bottle/<thread>`: fetching
  reads the agent's branches, and pushing hands yours over. It works whether
  or not the thread has a bottle right now. A branch you've switched to from it
  follows the agent's pushes, files and all, when nothing of yours is in the
  way (see Bottles). In the bottle, the agent's lane is
  its remote `agent` and yours is `user`, read-only. The agent can't rewrite
  or delete anything it has pushed. You can: `git push bottle/<thread>
  :refs/heads/<branch>` deletes the agent's branch too, if it's still what you
  last fetched of it, and is refused if the agent has pushed to it since.
  `curate integrate` does that for the branch it integrated. The rest stay
  until the thread is deleted.
- **Its agent** is told how to work: every branch it pushes is
  `genie/<feature>`, starting with `genie/<thread>`, it keeps pushing to it, a
  rebase or squash (only when you ask) is force-pushed over it, and it deletes a
  branch it's done with. bottle keeps what each force-push or delete replaced as
  the branch's next **version**, in its lane, out of every fetch's sight, so
  nothing pushed is lost and no history is made up without a record. They go
  when the branch does: `D`, or curate's integrate. A force-push is refused
  while your lane's copy of the branch has commits the agent never merged, so
  a rewrite can't leave your work behind. Once the agent has taken all of your
  copy and rewritten the branch, bottle deletes your copy, so your next push
  isn't refused as behind.

**Other repos.** A repo's threads can work in others too, a library's beside
the program that uses it, say:

```sh
bottle configure --git=~/src/app          # at /workspace/app in every thread's bottle
bottle configure --no-git app             # not in new threads' any more
bottle configure fix-it --git=~/src/app   # in thread fix-it's alone
```

Each is checked out at `/workspace/<name>`, at its own default branch, and the thread
has a lane there as it has in its own repo. Your remote for it, in that repo, is
`bottle/<repo key>/<thread>`, since that repo may have a thread of the same name.
The agent is told what they are, and to name a change's branch the same in each.
A thread keeps the path it was first given for each. One whose own repo is
`/workspace` has the others in `/workspace2`, since `/workspace` is a checkout.
A snapshot keeps them all. The thread has each one's shared notes too (see Notes).
It goes one way: the other repo's own threads don't
get this one.

A new thread has them from the start, and one there already gets them with its
next bottle, a paused one as it resumes. One given to a running thread alone, by
its name, is there at once, and to a stopped one as it's started. It's fetched
rather than mounted then: all its history, without old files' contents, which
git fetches as it needs them. Each snapshot has a copy of that until the thread
is paused and resumed, which mounts it. A feature of the repo's own comes then
too. The agent isn't told, so tell it if it should know. Its `~/AGENTS.md` says
so from then on. A sidecar gets the repo when it's next made. A thread keeps each repo it's had, even
once that's taken away from the settings, and one can't be taken from a thread,
so `--no-git` is refused with one. If one has moved, `--git` with where it is
now tells every thread that has it, or the thread given, as long as its name is
the same. A paused thread isn't resumed while one it has is missing, unless with
`--force`: it goes on without that one, whose part of the snapshot is kept until
it's back. A stopped one starts, and can be paused, though git can't read that
repo's history in it until then.

A thread is **running**; **stopped**, its VM stopped with the disk intact
(`bottle stop`, a crash, a restart); **paused**, its bottle deleted and a snapshot kept; or
**missing**, its bottle gone with no snapshot, leaving only what's in its
lane. A paused or missing thread can be **archived** (see Archiving).
Attaching to a stopped thread starts it, and to a paused one resumes it
in a new bottle. Either way only running processes are lost.

`bottle stop` stops a thread's VM, and its sidecar's, to give back their memory
for a while. Unlike a pause it's quick, asks the agent nothing, and keeps the
whole disk, installed packages and build output too, but it takes no snapshot.
bottle serve leaves a stopped thread alone, so no message or idle snapshot
starts it. `bottle start` (or `resume`) brings a stopped or paused thread back
without attaching to it, and its agent starts when you next attach.

One thing is done to a thread at a time. A command that would stop, start,
pause, configure, rename, or delete it while bottle serve is taking its idle
snapshot, or while another command is at work on it, says so and waits. Ctrl-C
gives up.

## Zones

A zone is a directory with threads, with the settings and shared notes its
threads have. Every repo is one, with nothing to set up. To have threads
somewhere that isn't a repo, make it a zone:

```sh
bottle zone init ~/work             # make a directory a zone (default: the one you're in)
bottle zone init ~ --name home      # called home, so its threads are home/THREAD from anywhere
bottle zone ls                      # every zone, and how many threads it has
bottle zone rm ~/work               # forget one, and its settings, by its name, key or whole path
```

A command works on the repo you're in, or, outside one, on the nearest zone at or
above where you are. So with `~` and `~/work` both zones, `bottle agent broker`
starts a thread of `~/work` in `~/work/docs`, one of `~` in `~/personal`, and one of
the repo's own in `~/work/app`, even if bottle has never been used there. Before
a thread is started this way, bottle says which directory it'd be in.

A thread of a zone that isn't a repo has no code or branches. Its bottle has its
notes, the notes the zone's threads share, and the global notes. `bottle
configure --git` gives it repos to work in, as it does any thread. A directory
that becomes a repo after it's made a zone stays as it was.

Give a zone's threads the `message-zone` permission, and they can list and message the threads
in it and in the zones beneath it (see Bottles):

    cd ~/work && bottle configure --permission message-zone

`bottle zone rm` refuses a zone with threads, archived ones too, or with anything
in its notes. There's no forcing it: delete those first. It never touches the
directory itself.

## Notes

Every thread has notes of its own: a repo its agent keeps at `/notes` in its
bottle, for what the work teaches it -- reproducers, research, tools it built,
leads it can't follow yet -- and Claude's auto memory, at `memory/`. The agent
commits to `main` and pushes as it goes, and your copy, `~/.bottle/<repo key>/<thread>/notes`, follows it (its `main`
tracks the agent's), so `x` on its row in the TUI opens them in Obsidian, current.
The first time, that adds them to Obsidian's list of vaults, restarting Obsidian if it's
running, since it only reads the list when it starts. Obsidian has no documented way to add
a vault, so this is the undocumented one: its `obsidian.json`.
A rename takes them along, and deleting the thread deletes them, having said so
first if there's anything in them.

Every thread also shares two stores of notes, for what every agent should know
beyond its own thread: the repo's, at `/repo-notes/<repo>`, for agents working in it
(how to build and test it, its gotchas), kept in
`~/.bottle/<repo key>/repo-notes`; and the global, at `/global-notes`, for
agents in any repo (how you work: your preferences, voice and style), kept in
`~/.bottle/global-notes`. Every agent reads them, so you approve what goes in.
A bottle checks out your `main`, and proposes on `genie/<feature>` branches in
a lane of its own, which you review as you would its code: each thread's lane
is a remote of the store, `bottle/<thread>` in the repo's and
`bottle/<repo key>/<thread>` in the global, and `curate review` and `curate
integrate` work as in your repo. Nothing a thread proposes reaches another
until you merge it. A thread that works in other repos too has each one's notes,
at `/repo-notes/<name>`, with a lane there named as in the global. One made before
threads could has its own repo's at `/repo-notes`, and the others' in `/repo-notes2`.

In each, `rules/` is what the agent is given without asking: a rule loads with
every session, or, with `paths:` frontmatter, when the agent reads a file it
names (`paths: ["**/*.groovy"]`). The rest is read when wanted. So a change
under `rules/` changes every agent's context: review it as such. Lines both
sides added to `rules/index.md` merge with both kept. A rename moves a
thread's lanes in them, and a delete leaves them.

`bottle`, with no command, is where you review them, in a TUI with three kinds
of view. In a repo it starts in that repo's view. Its first row is a way up to
the global view, marked when something waits there. Then come its shared notes
with what its threads propose to them, marked `rules/` where a proposal changes
what agents are given, then, under "From other repos' threads", the branches that
threads of other repos have for it that its main hasn't all of (nothing if there
are none), then its threads. Elsewhere, or after `-`, it shows the global view: the global notes and
what threads propose to them, then every repo, each marked with what waits in it
and `[current directory]` for the one you're in. A repo is listed even before
any thread has made its shared notes, which opening them makes. A thread's view
has the branches in its lanes, the ones it pushed and the ones you handed it,
newest first, by their last commit, and those the agent deleted, as what they
were last. Each says which lanes have it, `agent`, `agent deleted it`,
`user`, or `both` when they're at one commit, and otherwise how the agent's
differs from yours: `agent 2 ahead`, `agent 1 behind`, `diverged 2/1` (the
agent's commits, then yours), or `unrelated`, with no history in common. Then
comes its size, what deleting it with `D` would free once git collects its
garbage, then in brackets your branches at one of its heads, marked `@agent` or
`@user` when the lanes differ, and your own branches of it elsewhere, those that
track it or have its name, marked `behind 2`, `moved on 1`, or `diverged`, then
`review` if curate has a review of it, then `▸ 2 versions` if the agent rewrote
or deleted it: what it was before each such push, folded away until you unfold
them as vim does folds, `za` to toggle, `zo` and `zc` to open and close, and `zR`
and `zM` for every branch's. Another of the thread's branches keeps
what it shares. Under "Beside its lanes" is the rest of what the repo has of the
thread: your branches of its branches gone from its lanes, curate's reviews of
them, and the clean lines of reviews dropped that curate kept for commits nothing
else has, each with its size, and `D` to delete it. So a thread whose view is
empty has left nothing in the repo but the objects git collects. A thread that
works in other repos has each repo's branches under its name, its own first. In
another repo's view, a branch of its has the same keys, and enter goes to its
thread. A repo's view
has the same, under "Left over", of threads there are no more, and reviews whose
branch is gone. A repo's threads are a table, most recently active first: THREAD, ACTIVE,
STATE, SNAPSHOT (its age, then its size), GIT, NOTES, DISK (see Disks), RUNNER, SIDECAR, and GOAL, what its agent says it's for, cut off at the screen's edge. GIT is the disk space of
what the thread's lanes hold, in every repo it works in, and no other ref of that repo does, your fetched
copies of them and your own branches of them at their heads aside: what deleting the
thread, and those, would free once git collects its garbage. NOTES is the
disk space of its notes' folder, which is only its. Working out a GIT takes a
walk of the repo, up to half a second in a big one, and the NOTES a few
milliseconds each, which add up, so the TUI is drawn without them, `…` in
their place, and they fill in as they come, up to 8 walks at
a time, fewer with fewer CPUs (`BOTTLE_WALKS` to set it). A thread's branches' sizes come the same
way. `/` searches names alone. Enter only moves between views, into a repo or a thread,
and `-` goes back up, as vim-vinegar goes up a directory. Coming up leaves where
you came from chosen. Moving is vim's: `j` and `k`, `gg` and `G`, `}` and `{`
to a section's end and start (as by paragraph), and Ctrl-d, Ctrl-u, Ctrl-f, and
Ctrl-b by page, and `/` searches, `n` and `N` finding again. The TUI's own
keys are ones vim has no use for in a list, or netrw's, vim's file browser.

On a proposal, `d` shows its diff, then asks whether to accept it. Yes is
curate's review of it, all of it approved, integrated into `main` as the
agent's commits, and deleted from the thread's lane. What's accepted is the
commit you were shown: if the thread pushed to it since, nothing is, and you
read it again. One whose review you began with `c` is accepted from that
review. `c` begins its review in
curate instead, then leaves bottle, for you to carry it on with your own tools in
your own shell, which is moved to the review if `shell.sh` is sourced (see
[Install](../README.md#install)). A review you left unfinished is paused, not
lost. If there's no `curate` on your PATH, bottle does without: `d` merges it into
`main` as `git merge` does, and `c`, here or on a thread's branch, checks the branch out as
`git switch` does. What git can't do, for changes in the way or a conflict, it says,
and is yours to finish. `D` deletes it
from the thread's lane unaccepted, once you've typed its branch's name, with the
versions of it bottle kept and your fetched copy. Nothing is deleted if the thread
pushed to it since you were asked, or while you have a review of it begun. On any notes, a
thread's included, `x` opens them in Obsidian, as netrw opens a file with the
system's app, and `!` leaves bottle with your shell moved there. A program can't
move the shell it was started from, so `!` is only there when `shell.sh`'s
function is, to do it once bottle's gone. `a` on a thread, or anywhere in its view, leaves
bottle for the thread's agent, as `bottle agent` does (vim's `a` has no use in a
list). `R` renames a thread, as `bottle
rename` does, so a paused one only. `D` deletes a thread, as `bottle delete`
does, once you've been told what that loses and typed its name. `A` archives
it, as `bottle archive` does, asking first whether to pause one that has a
bottle. `P` pauses it, asking its agent to get ready as `bottle pause` does, or
resumes one that's paused or stopped, as `bottle start` does: its agent starts once
you attach (`a`). `S` stops a running one, as `bottle stop` does, without asking
its agent. vim's `A`, `P`, and `S` edit text, so they have no use in a list, and netrw's `P` opens a file in another window, which the TUI has no
use for. A row whose keys don't fit on the line under the TUI has them on two. `c` on a thread's branch begins (or goes
back to) curate's review of it in your repo, and leaves bottle, as for a
proposal. curate asks where it starts, from the branch's history, where
it left main the best guess: for a branch stacked on another, pick where that
one ends. `D` on a thread's branch deletes it
from the thread's lane, as `curate integrate` does, leaving the agent's own
copy, and its review in curate if it has one. Your lane's goes too if the
agent's has all of it, or another branch of yours does (the one you pushed it
from, say); if it has commits nowhere else, you're asked about it apart, and no
keeps it. So do your own branches of it, tracking it or of its name, no further
on than a head deleted, so nothing's lost that wasn't in it: not one that's
moved on, or that's checked out. You're asked y/N at once,
whether or not main has what's in it, which isn't checked, or to type its name
if curate has a review of it. A branch that has changed since it was listed is
kept.
`c` and `D` are for the agent's branches only, not one only you handed it. Without a terminal, `bottle` prints the view it would start in for a program to read, a line per row, its fields split by tabs, each table's header line before its rows with a PATH column last.

## Pausing

`bottle pause` snapshots a thread and deletes its bottle, so a thread you're
not working on holds no VM. The snapshot is the workspace and its worktrees,
wherever they are (every branch and stash, staged and unstaged changes,
untracked files, though not ignored ones like build output), and its agent's
conversation and memory, as the agent's feature says (see Features). Of the files, it holds only what git can't give back:
those the index has as they are come back from it, so a snapshot is the size
of the work, not of the checkout. `bottle agent` or
`bottle shell` resumes it, in a new bottle made from the repo's spec as it is
then, so a resume is also how a thread gets features added since. The thread
keeps the snapshot it resumed from until its next one replaces it: the TUI
shows each thread's snapshot, how big and how old.

Before the snapshot, bottle asks the thread's agent to get ready: an event from
its `snapshot` address, which the agent's instructions explain. It saves what
only its context has to its notes, pushes, clears large untracked files out of
the checkouts, and replies `snapshot` to that address; the pause waits for the
reply, as long as it takes, and shows you anything else the agent replies
meanwhile. Ctrl-C stops the pause and leaves the thread running; `bottle pause
--force` doesn't ask. One with no agent's session running isn't asked: there's
no one to get ready. Nor is one that's done nothing since its last snapshot
but finish the turn that answered it, and has been at rest 15 minutes since:
it got ready then, and still is. The pause snapshots it all the same.

bottle serve snapshots a running thread on its own, too, once its agent has
been at rest a while. The agent's hooks tell it whenever the agent is at work
(every prompt, tool use and stop). After 15 minutes with none, and work since the
thread's last snapshot, it snapshots the thread and keeps its bottle. It doesn't
ask the agent, since nothing is lost while the bottle is kept. It first samples the
bottle's CPU use, up to three samples of 5 seconds each, and puts the snapshot off
for 15 minutes if any core was over half busy in any of them, so it doesn't
disturb a benchmark running in the background. After 2 hours of putting it off,
with no work from the agent meanwhile, it takes the snapshot anyway. The archives
are made at the lowest CPU and I/O priority, and leave out untracked files over
8 MiB. A pause keeps them, since it deletes the bottle. So a thread whose runner
is turned off without a pause still has a recent snapshot here. To see
what the hooks said, the bottle logs each one, with its time, event, and tool, in
`~/.local/state/bottle-event/hooks.log`.

### Taking a thread over

A thread whose bottle is on a runner that's off (turned off, or booted into
something else, without `bottle runner detach`) can go on here from its latest
snapshot: `bottle agent fix-it` offers to take it over (onto `--runner`, if you
give one, else this machine). Whatever its bottle did since the snapshot is
thrown away, so it says what's at stake first: the runner, how old the snapshot
is, and what it has that the lane doesn't. You type the thread's name to agree;
with no terminal to type on it isn't offered. It resumes the thread here, its
runner this machine from then on, and attaches as it would have.

The old bottle is left on the runner, bottle's no longer: nothing starts it, and
bottle serve answers a machine only on the runner its bottle is bound on, so even
running it reaches nothing of the thread's. The runner is detached, and when
it's back, `bottle runner attach` says what that bottle has that the lane doesn't
(its unpushed branches, uncommitted changes) and asks whether to delete it;
until then bottle won't use the runner. One you keep stays there, answered by
nothing, and the next attach asks again; one whose thread has nothing newer than
it (no bottle, and no snapshot since) is kept unasked, and one whose thread
can't be found (its repo moved, or it was deleted) is asked about as that. The
runner's other bottles are untouched: once it's attached they're used as before.

### Disks

Every bottle has a disk for its root, `/`, where everything it changes goes:
64G unless you say. Some threads also need storage that a pause doesn't throw
away, for downloads that take long to fetch again, or databases they computed,
which don't belong in git. Any other disk is the thread's own, an ext4
filesystem in a sparse file on the runner its bottle is on, mounted in the
bottle at the path you give it:

```sh
bottle configure --disk /:100G                # every thread's bottle's root, 100G
bottle configure --disk /data:100G            # every thread's bottle has one at /data
bottle configure fix-it --disk /data:200G --disk /cache:20G   # this one's, over the repo's
bottle sidecar configure --disk /scratch:50G   # sidecars', their own
```

The size is how big it can grow, and a disk takes up only what's on it. The
bottle mounts each with `discard`, so what's deleted on it is given back to the
runner as it goes. A thread's are the repo's and its own, merged by path, with
the thread's size where both give one. A thread's sidecar has its own, never
the thread's. The bottle's agent is told what each of its own is for. The
TUI's DISK column says how much the thread takes up on runners, of how big its
disks can grow: its bottle's root and every disk of its own, those its spec no
longer gives included, which is what deleting it would give back. The SIDECAR
column says the same of its sidecar's. Each is what the disks take up on their
runner, not what their filesystems say.

A disk of the thread's own is made, empty, with the first bottle given one at
its path, and kept until the thread is deleted. A pause keeps it, and so does
archiving the thread. So does taking it out of the spec with `--no-disk PATH`.
The next bottle hasn't it, and one given it again has it back. The size only
grows, as the next bottle is made. A thread resumed on another runner takes its
disks there first, through this machine, sending only what has data, and
deletes them where they were once they're there whole. Deleting the thread
deletes them. The root is the bottle's, and goes with it. `--no-disk /` gives
it the size it'd have without: 64G, for the repo, and the repo's, for a thread.

A runner that's off keeps its disks. A thread taken over from it gets new
ones, empty, and `bottle agent` says so before you agree. A paused thread
resumed elsewhere while its disks' runner is off is a choice too: `bottle
agent` offers new ones, or you turn the runner on and they move as it resumes.
Either way, and for a thread deleted while its runner is off, the old ones are
left on the runner, which is detached, and `bottle runner attach` deletes them
without asking, since you agreed to that already. Nothing else deletes one.

`bottle disk ls` lists every disk on this machine, and `bottle disk --runner
RUNNER ls` a runner's: each one's parent, its size, what it takes up, and the
machine that has it mounted and where.

## Archiving

`bottle archive THREAD` puts away a paused thread you think you're done with,
and keeps all of it: its snapshot, its notes, and its lane. One with a bottle
is paused first, if you say so on a terminal, and refused without one. From
then on it's out of reach. The thread picker and every command that takes a
thread leave it out, but for `bottle delete THREAD`, which deletes it as it
would any thread. The TUI lists it last, under Archived, in a table
of the size of the snapshot it keeps, of what only it holds in git, and of its
notes (as the threads' SNAPSHOT, GIT, and NOTES have them). There enter goes into
it as into any thread, to look at its branches or delete them with `D`, though not to
review them, `x` still opens its notes, `D` deletes it, and `A` unarchives it. Its `bottle/<thread>` remote goes, so a fetch of every
remote (curate's, say) leaves it alone, though its namespaces stay in your
repo. Its proposals to the shared notes stay proposed, as a deleted thread's
do. A new thread can't take its name, and is told there's an archived one.
`bottle unarchive THREAD` brings it back as it was, paused, with its remote and
the upstreams of your branches that tracked it.

## Runners

A thread's bottle can run on another machine of yours, a **runner** added with
`bottle runner add`: its sessions, lane, notes and pause work as here, over
ssh. A bottle on one is a **drone**; your Mac stays the **controller**: your
credentials and your repos are here, and what a drone needs of them comes
here. A repo's threads are made on the repo's runner
(`bottle configure --runner desktop`), else here; a thread can have its
own (`bottle new fix-it --runner desktop`, or `bottle configure fix-it --runner
desktop`; `--runner local` is this machine, whatever the repo's). It applies
whenever the thread's bottle is made, so moving a thread is pausing it and
resuming it where it's to go: `bottle pause fix-it`, then `bottle agent fix-it
--runner desktop` (or `bottle configure fix-it --runner desktop`, to resume it
there later). Its
snapshot comes back here and goes out again, so it resumes whatever the
runner's CPU. A thread with a bottle can't be given another runner: pause it
first. The TUI shows where each thread runs, or will.

A drone's Claude gets its credential through this machine, so it can't reach
Claude while this machine is asleep or can't reach the runner.

A runner needs:

- Linux, with `/dev/kvm` usable by the user bottle logs in as (the `kvm` group)
- x86_64 or arm64
- git
- ssh from your Mac without a prompt: a key whose passphrase is in your
  Keychain (`ssh-add --apple-use-keychain`, `UseKeychain yes`), since bottle
  runs ssh in batch mode

Nothing else, and no root: bottle copies bottle-runner there, the build for the
runner's architecture that comes with the one it runs here (static, so
it runs on any distribution), and runs it over ssh. It's all a runner has of
bottle. (Untested on a real runner yet.)

- **`bottle runner add RUNNER --ssh DESTINATION`** checks a machine and adds
  it under that name. `DESTINATION` is what you'd give ssh: a `Host` from
  `~/.ssh/config`, or `user@host`. It says what the machine lacks that bottle
  can't set up itself, and copies bottle-runner over. Before each use of the
  runner, what differs of it is copied again, file by file: each file's
  sha256, from the manifest bottle-runner's build wrote beside it, against what
  the runner's `sha256sum` says of its copy, and only the files that differ
  are sent.
- **`bottle runner ls`** lists them: each one's state (attached, or detached
  and since when), bottle's bottles there, and what takeovers left there; **`bottle runner check RUNNER`** says
  what one is and lacks; **`bottle runner ssh RUNNER [COMMAND]`** is ssh there,
  on the connection bottle shares for it.
- **`bottle runner detach RUNNER [--offline]`** is for turning a runner off:
  it names the machines running there and asks before touching them (in a
  terminal; told no, or with no one to ask, it touches nothing and leaves the
  runner attached), then pauses the threads among them, all at once, each one's
  agent asked to get ready first as `bottle pause` asks it, so their snapshots
  are here and they resume anywhere (`bottle configure THREAD --runner local`,
  say, while it's off); stops the rest (sidecars, say); and lets it go, then
  says it's safe to turn off. A thread that isn't paused (Ctrl-C while its
  agent is getting ready) leaves the runner attached. Until it's attached
  again, nothing asks it anything: the TUI shows its bottles as
  `detached`, at once. Using one of them again (`bottle agent`, `shell`, and
  the like) attaches it again if it answers, and says it's still off if it
  doesn't. `--offline` marks one that's off already, unasked.
- **`bottle runner attach RUNNER`** attaches a detached runner again, once it
  answers, and names the machines detaching it stopped. Bottles left there when
  their threads were taken over (see Taking a thread over) are asked about
  first, each said with what it has that its lane doesn't, and deleted if you
  say so (kept, with no terminal); a runner with any left isn't attached by
  being used again: it says to attach it. Then the sidecars left there by
  threads paused while it was off are deleted, and the images nothing wants.
- **`bottle runner rm RUNNER`** forgets a runner bottle has no bottles on.
  Nothing on the machine is touched.

Runners are listed in `~/.bottle/runners.json`. On a runner, bottle-runner keeps
everything of its own in `~/.bottle`: its distribution (`~/.bottle/dist`),
the disks of the images built there, the machines and the HTTP cache; and bottle keeps a
bare mirror there of each repo its bottles use, in `~/.bottle/git`, which your
Mac pushes into as a drone is made, so its checkout borrows objects from the
runner's disk. A drone's machine is its runner's own, by its
name there (`bottle vm ls` here lists only this machine's).

A drone works as a local bottle does, with these differences:

- **Its connections are decided on the runner**, by bottle-vm there and its
  machine's policy, so public destinations go straight from the runner, and
  "private" means the runner's network: a drone doesn't get your Mac's VPN
  routes. DNS is the runner's. The cached hosts are answered on the runner.
- **What its policy routes comes to your Mac**: its git (fetches served from
  your repo, its `origin` fetched first for `upstream`; pushes into it, under
  the same rules as a local bottle's), its credentialed requests, ssh and
  messages, to bottle serve here, through bottle serve's sockets on the runner
  (`~/.bottle/services/KEY/`, KEY naming this Mac) that ssh forwards back. The
  runner never holds a credential.
- **All of it is one ssh connection per runner**: those forwards, and whatever
  bottle or an agent runs there, `ssh sidecar` included. So a key that asks
  before it's used asks once, and again if the connection drops, as when your Mac
  sleeps. If you say no, bottle doesn't ask again by itself, but the next thing
  run there does, an agent's `ssh sidecar` included. bottle serve keeps the
  connection open from the first of its bottles there it answers to the last (it's
  logged in `~/.bottle/logs/serve.log`). A bottle's machine there starts only once
  it's up, and if it can't be, the command that needed it says why. If it drops,
  the drones keep their public network, while what's routed is refused until it's
  back: it connects
  again, waiting up to a minute between tries.

A runner that's off is unreachable, not broken: bottle shows its bottles as
`unreachable`, a command for one fails at once, saying so, and nothing else
waits on it.

On a Mac, ssh's "No route to host" for a machine on your network is often
macOS refusing the local network to the process that asked: give the app you
run bottle from the Local Network permission (System Settings > Privacy &
Security > Local Network). bottle serve has the permission of whatever started
it.

## Sidecars

A thread can have a sidecar: a second bottle, on a runner of its own (a bigger
machine, say), with a spec of its own, for the jobs that want more than the
thread's bottle has. The thread's agent reaches it as `ssh sidecar` -- a shell,
a command, scp, git over ssh -- and is told so.

```sh
bottle sidecar configure --runner desktop --memory 32G   # what this repo's have
bottle sidecar configure          # shows it
bottle sidecar add fix-it         # gives the thread one
bottle sidecar configure fix-it --memory 64G --feature jvm:version=21   # its own
bottle sidecar configure fix-it   # shows it
bottle sidecar remove fix-it
bottle sidecar stop fix-it        # its memory given back, its disk kept
bottle sidecar start fix-it       # with the memory it's now configured to have
bottle sidecar shell fix-it       # a shell of your own there, while the thread runs
bottle sidecar exec fix-it -- make test   # one command there
bottle sidecar cp fix-it:build/report .   # a copy out of it (or into it)
```

`bottle sidecar configure` takes what `bottle configure` does (below). Without a
thread it sets what all the repo's threads' sidecars have, over what a new one
does, which is no features and 2G of memory. `--nested-virtualization` there lets
sidecars run VMs of their own. With a thread it sets that one's
own, over the repo's. A thread has a sidecar only once you give it one, with
`bottle sidecar add` or by configuring its own, and it needs a runner, its own or
the repo's. `bottle sidecar remove` takes it away.

It has the thread's repos, as they were when it was made, and their remotes,
pushes included: what the agent pushes from there lands in the thread's lane,
beside what it pushes from the thread's bottle. Two writers share the lane as
two people share a remote: a push that lost a race is refused, never lost, and
the agent is told to fetch, merge and push again. It's
scratch: it's made just before the thread's bottle, started with it, and
deleted with it, a pause included, which keeps nothing of it: what's worth
keeping there is pushed before. A running thread given a sidecar gets it at
once, and a stopped one as it's started. The agent isn't told, so tell it if it
should know. Its `~/AGENTS.md` says so from then on. A sidecar that's there is
never replaced or deleted while its thread runs, since it may be at work. Its
memory and nested virtualization change when it's stopped and started, with
`bottle sidecar stop` and `start` while the thread runs on, or with the thread.
Anything else, `bottle sidecar remove` too, comes when the thread's paused and
resumed. One you stopped stays stopped, whatever attaches to the thread, until you
start it, run something in it from here, or start the thread again. The TUI
shows each thread's sidecar's runner, and its state (`running`, `stopped`, or
`detached` while its runner is turned off: see `bottle runner detach`).

A sidecar's runner that's off holds nothing up. `bottle agent` and `bottle
shell` go on without the sidecar, saying so. A pause leaves it there. It's
deleted when the thread next gets a bottle, or once bottle finds its runner on:
the next time something's built or deleted there, or `bottle runner attach`. A
resume makes the thread's bottle
without one, saying so, and `bottle sidecar add THREAD` makes it once its runner is
back. The same goes for a sidecar that can't be made for any other reason.

## Credentials

Set once, for every bottle. Features declare the credentials they need (the
`claude` feature needs `claude`, a Claude subscription token; the `github`
feature needs `github`, a personal access token; the `teamcity` feature needs
`teamcity`, an access token; the `develocity` feature needs `develocity`, an
access key, which it reads from Gradle's own key file when that has one). `bottle auth set NAME`
stores one in the macOS Keychain (under the service `bottle`; one stored by an older bottle, under
`bottle`, is moved there the first time bottle reads it), read from stdin, or asked for on a terminal:
claude's is what `claude setup-token` prints, run anywhere.

A credential never enters a bottle. bottle serve keeps it, and attaches it as a header to the bottle's requests to the hosts the
feature named — `claude` names `api.anthropic.com`, `github` names `github.com`
and its API, `teamcity` and `develocity` name their `server`. The agent can spend the credential
against those hosts and can't read it, so an agent that sends everything it
holds to a stranger sends no token.

Spending it is not a free-for-all, though. Some requests would turn the
credential into one the bottle could hold: a token minted from it, an access
key provisioned, an SSH key or a deploy key added, a runner registered, a
codespace started. Each feature lists those routes (`forbid`), and bottle serve
refuses them outright, with the credential or without. Beyond those, each
attaches its credential only to the routes its tools were seen to use
(`allow`): `github` to reads (gh's REST reads and GraphQL, clones and
fetches), so no push and no REST write; `claude` to Claude Code's own
requests. A refused request comes back 403, saying why and that only the user
can allow it, as JSON to a client that asked for JSON, so gh and Claude Code
show it. A feature's `forbid` is also an assertion over its `allow`: an
allowed route that could reach a forbidden one fails the feature's loading,
as allowed too widely. GraphQL is one route, `POST /graphql`, so a mutation through it isn't
refused, so still give each credential no more than a bottle should have: a
fine-grained GitHub token without Workflows or Administration (or read-only),
a Develocity user without administrative permissions.

Tools in the bottle talk to those hosts over HTTPS as usual. TLS is opaque, so
for those hosts only, the bottle's machine routes the connection to bottle serve:
bottle-vm, which carries the machine's connections, completes the bottle's TLS
handshake with a certificate from the machine's **CA**, and gives bottle serve the
plain request, after a PROXY protocol header saying where it was going and
from which machine. bottle serve attaches the credential and makes its own verified
HTTPS connection to the server. Every other connection goes straight to where
it was headed, untouched. The host is also reachable when it's a private
address, since configuring it is what naming it means; nothing else about that
host opens up.

The machine's CA, and what it may answer for, are bottle-vm's: see bottle's README, "A machine's network".

A CLI doesn't know its token is being attached for it, and usually won't make a
request until it thinks it's logged in, so a bottle gets a **stand-in**: a fake
token, never a secret. A feature either writes one itself (`teamcity` puts one
in the CLI's config file) or names an environment variable for bottle to set in
every bottle with that feature (`claude` names `CLAUDE_CODE_OAUTH_TOKEN`).

A bottle whose features need a credential that isn't set says how to set it,
and goes on without: its requests reach the host unauthenticated.

```sh
claude setup-token | bottle auth set claude
bottle auth set teamcity      # asks for it
bottle auth list              # every credential features declare, and which are set
bottle auth rm teamcity
```

Bottles pick up a change when they next start.

## Features

A bottle's image is built with its features when it's made, if it isn't built
yet. Each image records what it was built from, so an image whose features (or
the base underneath) have changed since is stale: the next bottle rebuilds it.
After a build or a deletion, bottle deletes the images that no bottle uses and
that no bottle made now would be on: not a paused thread's, nor what a repo's
next thread would have. Each
runner keeps its own images, built for its own CPU.

An image's packages are kept up to date too. Before a new or resumed thread gets
its bottle, bottle asks the image's apt repositories whether they have newer
versions of what's installed, which takes a few tenths of a second. If they do, it says which, and apt
updates them. The packages are a disk of their own, which is updated in a
copy that takes its place, and the features' `install.sh` scripts run again on
top. Bottles there already keep the image they were made from. If a repository
can't be reached, as when you're offline, bottle says so and uses the image it
has. An update that apt holds back isn't tried again until there's a newer
version.

Features, in the [Dev Container feature](https://containers.dev/implementors/features/)
format (a `devcontainer-feature.json` per directory, and an `install.sh` for
what it needs beyond what it declares):

- `agent`: what agents share, for an agent's feature to depend on: `bottle-event`, which
  brings events into an agent's session, gives the agent its tools for other
  threads, and tells bottle serve that it's at work.
- `tools`: a minimal working environment (ripgrep, fd, jq, curl, vim, tmux, shpool, ...).
- `jvm`: Eclipse Temurin JDKs, from Adoptium's signed apt repository. Options:
  `version` (default `25`), the default `java` and `JAVA_HOME`; and
  `additionalVersions`, more JDKs alongside it, e.g. `17,21`. Every JDK is in
  `/usr/lib/jvm` (also as `/usr/lib/jvm/jdk-<version>`), where tools like
  Gradle's toolchains find them.
- `python`: Debian's Python 3, with `venv`, `pip`, and `python` as a name for
  it. `pip install` works without a virtualenv: Debian's PEP 668 marker is
  removed, since a bottle is disposable and a new one undoes whatever an
  install breaks. Option: `externallyManaged` (default `false`) keeps the
  marker, and Debian's behaviour, if you'd rather work in a venv.
- `cc`: gcc as `cc`, with the C library headers (`libc6-dev`, which gcc only
  recommends and every link needs): what cargo needs to link build scripts,
  even when the output is wasm. And `make`, which the C a build script builds
  (a crate's bundled library, say) often needs: `configure`, then `make`. No
  g++.
- `rust`: Rust through rustup 1.29.2 (checked against its checksum): a
  toolchain with clippy and rustfmt, in a shared `RUSTUP_HOME`
  (`/usr/local/rustup`) the bottle's user owns, so `rustup target add` needs no
  sudo; `cargo`, `rustc` and `rustup` are in `/usr/local/bin`. `cargo install`
  puts programs in `~/.cargo/bin`, on login shells' PATH. Brings `cc`.
  Options: `toolchain` (default `stable`), `components` (default
  `clippy,rustfmt`) and `targets` (default none), comma-separated.
- `chromium`: Playwright for Python, with the headless Chromium build it's
  made for (`playwright install --with-deps --only-shell chromium`, at
  `/opt/ms-playwright`, in the image), to see a built web page actually
  render; Chromium's own `--screenshot` captures before scripts have run.
  Brings `python`. Option: `playwright` (default `1.66.1`); its Chromium comes
  with it.
- `claude`: an agent, Claude Code, from Anthropic's signed apt repository, ready to work:
  every directory is trusted (the bottle is the sandbox), first-run setup is done, it reaches the
  API through bottle serve, which holds the `claude` credential
  (`bottle auth set claude`) so the agent can spend its own subscription
  token without ever being able to read it, and it reads
  bottle's context for the agent (`~/AGENTS.md`) as its instructions. Sessions
  start on Opus 5.6 at medium effort, with a status line under the prompt
  saying how much of the context window the session is using
  (`context 45k / 200k (22%)`). Claude leaves your terminal's title alone, and
  attaching to a thread sets it to the thread's name. It also
  has a channel, the `agent` feature's `bottle-event`, an MCP server that brings events into a
  running session (`bottle vm exec MACHINE -- bottle-event send -f FROM TEXT`, which
  waits until the session takes it) and gives the agent a `send` tool for
  messages to other bottles: bottle serve delivers each one as an event whose `from`
  is an address for answering the sender, issued to the recipient and good
  from no other bottle, and answers once that session has taken it (404 for no
  running bottle the sender may reach that way, 504 for no session that took it
  in time). Only a bottle with the `message-zone` permission (see its spec, below)
  can start a conversation, by a bottle's name; any other can only answer.
  Claude Code
  runs the channel when started with `--channels plugin:events@bottle`, as bottle
  starts it. The channel is a plugin that the feature installs and allows in
  Claude Code's managed settings, which allow no other channel. Options:
  `permissionMode` (default `bypassPermissions`: the bottle is the sandbox),
  `theme` (default `dark`), and `tui` (default `default`: `fullscreen` would
  capture the mouse, and a bottle has no clipboard to copy to instead).
- `github`: GitHub's CLI, `gh`, from GitHub's signed apt repository, with `gh`
  and git both authenticated to github.com by bottle serve, which holds the
  `github` credential. `bottle auth set github` stores a
  [fine-grained personal access token](https://github.com/settings/personal-access-tokens):
  what the token may do is what a bottle may do on GitHub, and a push there
  doesn't pass through your repo the way a push to a bottle's remote does, so give
  it just the repositories and permissions the agent needs. GitHub's ssh
  remotes (`git@github.com:...`) are fetched over https instead, since a bottle
  has no ssh key.

  ```sh
  bottle configure --feature github
  ```
- `teamcity`: JetBrains' [TeamCity CLI](https://www.jetbrains.com/help/teamcity/teamcity-cli.html),
  verified against JetBrains' signature from its GitHub release, with its access token
  held by bottle serve rather than the bottle (see Credentials).
  Options: `server` (required), the TeamCity server, e.g.
  `https://teamcity.example.com`; `version`, the CLI release (default `latest`); and `readOnly`
  (default `true`), which blocks everything but GET, so a bottle can read
  builds but not start or change anything; pass `readOnly=false` to let it
  start them. A token with read-only permissions is the real boundary.

  ```sh
  bottle configure --feature teamcity:server=https://teamcity.example.com
  ```
- `develocity`: [Develocity's MCP server](https://docs.develocity.ai/2026.3/integrations/agentic-ai/mcp-servers/ai-agents/)
  for Claude Code, with its access key held by bottle serve rather than
  the bottle. The key is read on the machine from Gradle's
  `~/.gradle/develocity/keys.properties` (`server=key` lines, as
  `./gradlew provisionDevelocityAccessKey` writes them) each time the bottle
  starts, so there's nothing to log in to; a server the file has no line for
  uses the one `bottle auth set develocity` stored instead. Develocity serves MCP itself, so
  nothing is installed: the server goes in Claude Code's user config, which
  the feature writes whether or not `claude` is in the spec (it installs after
  it when it is). The server's API is authenticated the same way. Options:
  `server` (required), the Develocity servers, separated by commas, e.g.
  `https://develocity.example.com`, each with its own key and its own MCP
  server in Claude Code, `develocity-<host>` (`develocity-develocity-example-com`); `keyFile`, where the keys are (default
  `~/.gradle/develocity/keys.properties`); `testDistributionServer`, a server test distribution goes to instead,
  such as an edge server, for a build that takes one from the
  `testDistributionServerUrl` Gradle property, which the bottle's
  `~/.gradle/gradle.properties` sets. The key goes there too, so the file needs a
  line for it. The key's user needs the "Access build
  data via the API" permission, and should have no administrative ones. The
  bottle's own `~/.gradle/develocity/keys.properties` has a line for each
  server with the placeholder in place of its key, so Gradle needs nothing set:
  bottle serve puts the key where the Develocity plugin presents it, for Build Scans,
  the build cache, test distribution and predictive test selection, and refuses
  to mint tokens (`/api/auth/token`) or provision access keys. A server on a private address, as one behind a
  VPN often is, is reachable because the credential names it.

  ```sh
  bottle configure --feature develocity:server=https://develocity.example.com,https://ge.example.com
  ```

A feature can take options: `FEATURE:OPTION=VALUE[,OPTION=VALUE]`, e.g.
`--feature jvm:version=21,additionalVersions=17,11`. Options left out take
their defaults.

bottle runs features itself (no Dev Container tooling or Node) and supports a
subset of the format: `id`, `version`, metadata, `options` (string and boolean),
`containerEnv`, `dependsOn` / `installsAfter` naming local features, and
`customizations.bottle` (`agent`, which makes the feature an agent, the credentials a feature needs, the hosts each one is
attached to, the stand-in it wants and the routes it's refused, allowed or
rewritten on, `cache`, the hosts whose downloads are
kept, `buildCache`, the hosts and paths whose files never change, kept for image builds alone, `apt`, the repositories, architectures, and packages it installs, all features' together
in one step before their `install.sh`, `requiredOptions`, the options a user
has to set, and `context`, a sentence or two for the agent about what the
feature gives it, added to `~/AGENTS.md` with `${option}` filled in).
Anything else in a definition is an error. Remote features aren't supported.
As an image is built, each `install.sh` is announced (`Installing feature jvm`).
What it downloads from what any feature's `cache` or `buildCache` names is kept
for the next build.

### Adding an agent

An agent is a feature, and the rest of bottle doesn't tell one agent from another. So
adding one is adding a directory to `bottle/features/`, whose name is what
`--feature` takes. Its `install.sh` installs the agent and makes it read
`~/AGENTS.md` as its instructions. Its `devcontainer-feature.json` depends on the
`agent` feature, and says how to run it:

```json
{"id": "example", "version": "1.0.0", "name": "Example", "dependsOn": {"agent": {}},
 "customizations": {"bottle": {
   "agent": {"name": "Example", "session": "session.sh", "message": "message.sh",
             "state": {"path": ".example", "exclude": ["cache"]}}}}}
```

- `name` is what bottle calls it to you.
- `session` is a script beside the JSON, in POSIX sh, that starts the agent in the
  thread's first checkout, or carries on with its last conversation there. Its
  arguments are `NAME=DIRECTORY` for each set of rules the thread follows (see
  Notes), then `--`, then the path of each checkout. It ends by running the
  agent with `exec`. bottle sends the script to the bottle as a session
  starts, so a bottle that's already there runs the one you have now.
- `message` is a script too, sent the same way, that hands the agent's session the
  message on its stdin. Its arguments are the address the message is from, which
  the agent answers by, and how many seconds to wait for a session to take it. It
  exits 0 once one has, and 75 if none did. It can be left out, and then the agent
  can't be sent messages: a pause doesn't ask it to get ready, another thread's
  message to it is refused, and `list_threads` says so.
- `state` is what a snapshot keeps of it: a directory in the bottle's home, less
  what `exclude` names. It should hold the agent's conversations, and a resume
  puts it back. A snapshot keeps this of every agent the bottle has.

Its credential goes in `credentials`, as any feature's does. `features/claude` is an
example of all of these.

The `agent` feature installs `bottle-event`, and the agent's own feature has the
agent run it:

- `bottle-event activity` on each prompt and tool use, as from a hook, says the
  agent is at work. Without it, bottle serve takes no idle snapshots of its thread.
- `bottle-event serve` is an MCP server, with the tools `send`, `set_goal`, and the
  rest. It also passes what `bottle-event send` queues on to the session, as
  Claude Code's channels take it (`notifications/claude/channel`), which is how
  claude's `message` works. An agent whose MCP client doesn't take those needs
  another way for its own.

### A repo's own feature

A repo can have one feature of its own, in `.bottle/feature/`
(`devcontainer-feature.json`, and an `install.sh` if apt can't do all it
needs), for what that repo alone needs,
such as the cross compilers its build uses. Every bottle made for the repo
gets it, without its spec saying so, read from the commit the bottle's
checkout of it starts at, so an uncommitted change doesn't reach an image. It
supports less of the format: `name` and `description`; `dependsOn`, which
names features bottle ships, with options (`{"rust": {"targets": "..."}}`),
merged into the spec's own option by option, an option both set differently
being an error; and `customizations.bottle.apt`'s `packages` and
`architectures`, from Debian's repositories. Its dependencies can't have
credentials, or depend on a feature that has: those are the spec's to grant. No
feature bottle ships may be called `repo`, the id a repo's own feature has.
A repo's bottles have an image of their own, rebuilt in place when the feature
changes. A thread that works in other repos has each one's feature too, all in one
image. Another repo's that can't be had, for a mistake in it or an option its own
repo or the spec sets differently, is left out, and bottle says so as it makes the
bottle, since the thread's own work doesn't need it.

## Bottles

Bottle makes each bottle (`engine/src/bottles/`) from a
**spec**: its features and memory (`bottle configure` sets a repo's). Its name
is its identity, and its thread's: a name that's taken is refused. Its
record is kept with its thread, in bottle's home
(`~/.bottle/<repo>/<thread>/bottles/<name>.json`), and it goes with its thread.

```json
{"features": ["claude", "jvm:version=21", "tools"], "memory": "8G"}
```

A spec can give the bottle's `disks`, each one's size in G by its path
(`"disks": {"/": "50G", "/data": "100G"}`, see Disks): `/` the disk what it
writes goes to, sparse, so it costs what it holds, and 64G if it doesn't say. A
spec from before disks were one thing says `"disk": "50G"` for its root, which
is read as if it said it in `disks`.
Its VM gets every core of the machine it runs on, up to 16.

A spec can also give the bottle `permissions`, what bottle serve lets it do beyond
what every bottle may. There's one, `message-zone`: to list threads, and to send messages
to a running one's bottle by its name rather than only answer one. The list is the zones
in reach, as they nest, each with its threads but the archived ones: when each's agent last worked,
its bottle's name if it's running, its goal, the links it claims, and its permissions. Any thread's agent
says what the thread is for, its goal, in a line of 150 characters at most, and can
ask for its own as the list has it. It can
claim a link to an issue, a pull request, or the like that its thread works on, and take it
back: an http or https URL, of 512 characters at most, and 64 of them. More than one thread can
claim the same one. A spec can also give `labels`
(`{"labels": {"thread": "fix-it"}}`; bottle's say which thread a bottle is for).
bottle serve checks the bottle's spec, never the bottle; the bottle sees its
permissions as `BOTTLE_PERMISSIONS`, so its tools know what to offer. A thread's
bottle has them only if you give them to it, or to its repo, with `bottle
configure --permission`. They reach only the threads of its own zone and those
beneath it (see Zones): a thread of `~/work` reaches those of `~/work/app`, and not
those of `~/personal/app`. Whoever is asked can answer, whatever its zone. An
agent acts on a message as it would on you, so give `message-zone` only to a thread you'd
trust with every thread it reaches. Taken away, a permission is gone with the thread's next bottle.

Each of its repos is checked out at a path of its own, any absolute path
(bottle's: the thread's repo at `/workspace/<repo>`, its notes at `/notes`). Its objects are mounted read-only, so nothing is
cloned and the bottle can't change the repo except by pushing to a remote
it's served. So the repo has to have all its objects: one that borrows some from
another (`git clone --shared` or `--reference`) is refused, and told how to copy
them in. A small repo's objects, such as bottle's notes, are fetched instead, since
each mount is one of the few devices a VM can have on x86_64. If a machine has no
room for all the mounts asked for, the last of them are fetched as well. The first is its machine's workdir, where `bottle vm shell` and
`bottle vm exec` start, and where an SSH login goes. What's checked out there is
a branch (the repo's, else origin's) or a commit, by default the origin
remote's default branch, or, if there's no origin, whatever the repo has
checked out.

Each is served the remotes it's given, `NAME:fetch=VIEW[,push=ns/NAMESPACE]`, live, at
`http://git.bottle.internal/<PATH>/<NAME>`, which bottle serve answers. What a fetch
sees is one of three views:

- `upstream`: your repo's upstream (its `origin/*` branches), read-only.
  Fetching first fetches your repo's `origin` on your Mac, so the bottle gets
  the upstream's latest even if you haven't fetched. A new bottle starts with
  what your repo has, so it doesn't wait for that. If it mounts the repo's
  objects, it's given the refs of all its remotes and fetches nothing, unless
  the repo is shallow.
- `heads`: your repo's own branches: how the agent sees what you've integrated.
- `ns/NAMESPACE`: the refs in one [git namespace](https://git-scm.com/docs/gitnamespaces)
  of your repo, and nothing else.

With `push`, pushes go into that namespace. **Your checked-out branches follow
a push**: a branch of yours whose upstream is a remote reading that namespace
(bottle's `bottle/<thread>`, so any branch you got with `git switch` after
fetching it) is fast-forwarded to what the bottle pushed, files and all, in
whichever worktree has it checked out, and the remote's tracking refs are
fetched. Only when nothing would be lost: a branch with commits of yours, a
change in the way, or a worktree in the middle of a merge, rebase,
cherry-pick, revert or bisect is left alone. One you're reading in curate comes
along through `curate git`, so what arrived is unread in your review. A branch
checked out nowhere moves without files, but not on a rewrite if it's under
review in curate, whose base the rewrite may have moved: the bottle is told to
tell you. The fetch runs with your repo's hooks, as yours would. The push succeeds either way, and its
output tells the bottle what moved and what didn't (`remote: bottle: ...`);
bottle serve logs it too. `git config bottle.follow false` in your repo turns it
off. A namespace is what confines the
bottle: every ref its `receive-pack` resolves is inside it, and your own refs
aren't advertised to it at all. A push may force-push or delete a branch, and
what it replaced is kept as the branch's next version, so nothing you've read is
lost; your branch checked out where the rewritten one was follows the rewrite,
as it does a fast-forward; no other
bottle may push into the same namespace, but one it may ssh to; and your repo's own hooks don't run.
Reading one namespace and writing another makes a two-lane exchange, where
neither side's push is ever refused for what the other did: that's how
[bottle](bottle/README.md) gives each thread its lane (`origin:fetch=upstream`,
`host:fetch=heads`, `agent:fetch=ns/T-out,push=ns/T-out`, `user:fetch=ns/T-in`).
A repo given none gets `origin` (`upstream`) and `host` (`heads`), both read-only.

`~/AGENTS.md` says what the bottle, its remotes and its features are, and,
after that, what its maker adds: bottle's say how to work in a thread.

Its machine runs on a runner: `local`, this machine, by default, or one added
with `bottle runner add`. The image is built there if it isn't yet, and the
spec's memory must fit that machine.

A bottle can be let ssh to another (bottle's thread, to its sidecar), which must
exist already: `ssh NAME` in this one is a login there, as `genie`, and so are scp and git over ssh. That's all it
reaches: NAME's address goes to that bottle's sshd and nowhere else, never to
a machine on your network. It's the bottle as it was when the grant was made:
one made again under the same name isn't reached until this one is made again
too. Bottle doesn't start it: start both. The two may push into the same
namespaces, as two people share a branch: a push that lost a race is refused,
not lost.

bottle-vm keeps its state (machines, disks, the HTTP cache) in
`~/.bottle`, and bottle its own (threads, bottles' records, runners) in `~/.bottle`; `BOTTLE_VM_HOME` and `BOTTLE_HOME`
name others.

## bottle serve

`bottle serve start|restart|stop` starts, restarts, or stops the background process that serves what
bottles' machines route to it. A machine decides each TCP connection the bottle opens
itself, by the network policy it was made with (`network.json` in its
directory): public destinations go straight there; private addresses are
refused, but for a name allowed private; bottle serve's services are routed to its sockets, one per
service (`~/.bottle/services`; a runner's machines', forwarded there, on sockets of that runner's own, so a machine is answered only as a bottle on the runner it's on): git (`git.bottle.internal`, the bottle's git remotes), messages
(`messages.bottle.internal`), the threads in reach (`bottle.internal`, with message-zone), ssh to
other bottles, and credentials' hosts. Each name is under `.internal`, which is kept for private
use: no one else's. A refused
connection is reset, and logged in the machine's `boot.log`. A bottle's names
are looked up by the machine it runs on, with its resolver, as they're asked;
a bottle has no UDP or IPv6. A machine starts with nothing but its name
(`bottle vm start MACHINE` works without bottle serve); what it routes to bottle serve is
refused while bottle serve isn't running. bottle serve logs one line per connection it
serves, in `~/.bottle/logs/serve.log` (`src/serve/`).

bottle serve starts automatically when a command needs it, and when it starts it
picks up the bottles there are. It stops itself once there's no bottle left to
answer: when the last is deleted, or its thread paused or stopped. While it's stopped, a running bottle's
connections go on as its policy says, but for what it routes to bottle serve
(its services, ssh, credentials' hosts), which is refused. A command that finds it running other code (another
checkout's, or this one's before it changed) restarts it first, and says so. `bin/bottle` restarts it too, with `bottle serve restart --if-running`,
whenever it rebuilds bottle, so a bottle's ssh never reaches the new bottle-runner the old way.

## Commands

| Command | |
| --- | --- |
| `bottle new THREAD [--from BRANCH] [--runner RUNNER]` | Start a thread: its bottle and its lane |
| `bottle agent [THREAD] [--runner RUNNER] [--force]` | Attach to the thread's agent, the one of its features that's an agent, starting the thread if it's new, or offering to take it over if its runner is off |
| `bottle shell [THREAD] [--runner RUNNER] [--force]` | Attach to the thread's shell, starting the thread if it's new |
| `bottle exec [-t] THREAD [--] COMMAND...` | Run one command in a thread's bottle, wherever it runs, and exit with its status |
| `bottle cp SRC DST` | Copy into or out of a thread's bottle, wherever it runs: `THREAD:PATH`, or a path here |
| `bottle stop [THREAD]` | Stop a thread's bottle, and its sidecar, keeping their disks |
| `bottle start [THREAD] [--runner RUNNER] [--force]` (`resume`) | Start a stopped thread, or resume a paused one, without attaching to it |
| `bottle pause [THREAD] [--force]` | Ask its agent to get ready, snapshot the thread, and delete its bottle (--force: without asking) |
| `bottle` | A TUI of your repos and threads: what threads propose to the notes they share, waiting for your review, the notes themselves, and each thread's branches |
| `bottle rename THREAD NEW` | Rename a paused thread: its record, lane and remote (its branches keep their names) |
| `bottle delete [THREAD] [--yes]` | Delete a thread: its bottle, its lane, its remote, and its notes |
| `bottle configure [THREAD] [--feature F] [--no-feature F] [--memory M \| --no-memory] [--disk PATH:SIZE] [--no-disk PATH] [--runner R \| --no-runner] [--nested-virtualization[=false] \| --no-nested-virtualization]` | The repo's spec and runner, or a thread's: features, memory and disks, where it runs, and whether it can run VMs; shown without options |
| `bottle configure [THREAD] [--permission P] [--no-permission P]` | Whether its agent can list and message the threads of its zone and those beneath (see Bottles) |
| `bottle configure [THREAD] [--git PATH]`, `bottle configure --no-git NAME` | The other repos its threads, or one thread, work in too (see Threads) |
| `bottle sidecar configure [THREAD]` | What the repo's threads' sidecars have, or a thread's own (see Sidecars) |
| `bottle sidecar add` / `remove` / `shell` / `exec` / `cp` | A thread's sidecar: `shell`, `exec` and `cp` as for its bottle |
| `bottle zone init` / `ls` / `rm` | The directories with threads: make one of a directory that isn't a repo, list them, and forget one with nothing in it (see Zones) |
| `bottle runner add` / `ls` / `check` / `ssh` / `detach` / `attach` / `rm` | The other machines bottle makes bottles on (see Runners) |
| `bottle auth set` / `list` / `rm` | Credentials bottles get (see Credentials) |
| `bottle serve start` / `restart` / `stop` | What bottles' machines route to bottle: their git, credentials, ssh and messages; it stops itself once every thread is paused |
| `bottle vm ...` | bottle-runner, which runs every bottle's VM, its machine, and builds images: `bottle vm ls`, `bottle vm stop MACHINE`, and the rest (see [its commands](../vm/README.md#commands)) |

Each command records what it did in `~/.bottle/logs/bottle.log`. One that takes
longer than `BOTTLE_SLOW` seconds (a fifth of a second unless set) also records where
the time went, under `timing`: how long it took, how much of that was the
processes it ran, and each of them, with when it started and how long it took.
`bottle agent` and `bottle shell` record theirs just before they attach.
In the TUI it's each view, from your key to its being drawn, the first from
bottle's start. Time spent waiting for you to answer isn't counted, and a fast
command records nothing more. So when bottle feels slow, see what it says:

    grep -A30 ' timing ' ~/.bottle/logs/bottle.log | tail -40

Building an image shows what its steps say, each line with how long the build
had taken by then (`[12.3s]`). The same is in a file for each build in
`~/.bottle/logs/builds`, the last 20 of them, however the build ended. When a step
says nothing for 30 seconds, the build says what's running in its VM, so if one
seems stuck, wait for that before pressing Ctrl-C. A build's VM is a machine like
any other, so while it runs, `bottle vm ls` lists it (`build-...`) and
`bottle vm shell MACHINE` opens a shell in it. The next build deletes the machine of one that
was killed.

Making, starting or resuming a bottle on a terminal also shows each step as it
goes, with how long it's taken. The same steps are in the log, in parentheses,
and within them what the bottle spent the time on, such as each fetch of a new
bottle's repos.

A thread is named THREAD in its own zone. From anywhere else, it's ZONE/THREAD, in
every command that takes a thread:

    bottle exec bottle/perf -- git status
    bottle cp build.log bottle/perf:/tmp/

ZONE is the zone's name, a repo's being the repo's, or its key (`bottle-eef4d7e8`),
which is its name and a hash of its path. If two zones have one name, only their
keys will do, and `bottle zone ls` shows those. In `cp`, a path here that looks like one is
given as `./ZONE/THREAD:PATH`.

Leave the thread out, on a terminal, and you choose it from a list: the
repo's threads, most recently active first, with their state. Move with j/k
or the arrow keys, Enter to choose, q or Esc to leave. For `agent` and
`shell` the list starts with a new thread, which asks for its name.

**`bottle new`** starts from origin's default branch, or `--from BRANCH`.
`bottle agent` and `bottle shell` given a thread that doesn't exist list the
repo's threads, in case it's one of them mistyped, and ask whether to start
it. Say yes and they start it as `bottle new` would, from origin's default
branch, and attach to it. Without a terminal they refuse, and `bottle new`
starts it.

**`bottle delete`** says first what deleting would lose: branches in the lane
that aren't on your branches or origin's, work in the bottle that never
reached the lane, and its notes, if there's anything in them. Then it asks you to type the thread's name. Without a
terminal it needs `--yes`.

**`bottle configure`** shows the repo's spec, which every new bottle of its
threads is made from, and changes it: `--feature` adds a feature (one there
already gets the options given), `--no-feature` takes one away, by its name
alone, `--memory` sets it (`--no-memory`: the default again), `--disk PATH:SIZE`
gives its threads a disk, or its root's size with `/` (see Disks), `--no-disk PATH`
takes one away, and `--runner` sets where its threads' bottles are made (see Runners;
`--no-runner`: this machine again). Bottle checks the spec
before bottle saves it: that it's valid, while whether its memory fits is
checked against the runner each bottle is made on. `--permission` gives them
`message-zone` (see Bottles), and `--no-permission` takes it away. A repo's spec can't give
`labels`: bottle labels each thread's bottle with its thread itself. Every repo's spec has `tools`, which has the shpool
every thread's sessions run in: it can't be taken away, and a spec saved
without it gets it. `--git` and `--no-git` are for the other repos its threads
work in (see Threads). A repo with no spec gets just that, and 2G of memory; add
an agent, such as `claude`, for `bottle agent`.

When what an agent runs takes all of a bottle's memory, the agent and your sessions
(shpool) stay responsive: the kernel leaves the memory they use alone (up to a
quarter of the bottle's) and gives them the CPUs first. Nothing is held back
for them: what runs out is what the agent runs, and the kernel's OOM killer picks
among that, as it would anyway.

```sh
bottle configure --feature claude --feature jvm:version=21 --memory 8G --disk /:50G
bottle configure --no-feature jvm
```

`--nested-virtualization` lets the bottles run VMs of their own, with KVM, for a
repo whose tests boot them, and `--no-nested-virtualization` takes it back. It's
off unless you ask, because it opens more of the kernel of the machine they're on
to what's in them: the code that runs a VM's VMs has had bugs that let one take
over that machine. A bottle's VMs share its memory and cores, and its network's
rules. The machine has to allow it, or the bottle doesn't start and says why. A
Mac needs an M3 or newer, and macOS 15 or newer. Linux allows it by default
(`/sys/module/kvm_amd/parameters/nested`, or `kvm_intel`, says `1` or `Y`).

**`bottle configure THREAD`** does the same for one thread, which has the repo's
settings but for what it's given of its own: features it adds, or gives other
options (`--feature jvm:version=21` over the repo's `jvm`), disks it adds or
makes bigger, its root's included, and its own memory, runner, and nested
virtualization. It can't take away a feature or a disk the repo gives. Each `--no-...` takes its own away, and it has the repo's again. A thread
of a repo with nested virtualization goes without it with
`--nested-virtualization=false`. The repo's changes reach it, but for what's its
own. Shown, what it overrides says so. A running thread's memory and nested
virtualization, its own or the repo's, change when it's stopped and started
(`bottle stop`, then `bottle start`). Any other change comes with the
thread's next bottle (`bottle pause`, then `bottle agent`); a thread with a
bottle on another runner than the one it comes to is refused: pause it first.

```sh
bottle configure fix-it --memory 16G    # this thread only
bottle configure fix-it --runner local  # resumes here, whatever the repo's runner
bottle configure fix-it --no-memory --no-runner
bottle configure fix-it                 # shows it
```

## Development

```sh
cargo xtask test -- -p bottle -p bottle-engine
```

bottle is a Rust program (this directory, in the repo's Cargo workspace; `bin/bottle` builds and runs it
from a checkout), on a library, `bottle-engine` (`engine/`). The library does things, and the program
asks for them. `src/cli/` has what you type, what's printed, what you're asked, and what bottle's
process is replaced by. `src/serve/` is bottle serve, and `src/hook.rs` is what git runs for a push.

The engine has no terminal, and knows nothing of who asked. It runs machines, and has images built, only
by running bottle-runner, never by linking what's in it. `tests/boundary.rs` checks both. In
`engine/src/`, a thread is `threads/`'s, and its bottle is `bottles/`'s, through `engine.rs`. `task.rs`
has who's told how an operation goes, and what cancels it. `runner/` has the other machines bottles are
on. `features/` has features, and says what a feature's `devcontainer-feature.json` may hold, which
`features/format_tests.rs` checks. `images.rs` has what builds their images.

### bottle-runner

What needs a machine's disks, processes, or network runs where the machines are, in one program,
`bottle-runner`. Bottle runs it here, and over ssh on a runner, in the same way. It wires together
libraries that know nothing of bottle, and gives each a group of commands. The commands, their
arguments, and what they print are bottle-runner's, and the libraries have none:

| Command | Library | |
| --- | --- | --- |
| `vm ...` | `bottle-vm` (`vm/machine`) | Machines: `bottle vm ls`, say |
| `disk ...` | `bottle-disk` (`vm/disk`) | Disks, each on its parent if it has one: `bottle disk ls` |
| `build NAME (--parent DISK \| --copy DISK) --size GIB [--label K=V]...` | `bottle-build` (`bottle/build`) | A disk made by steps run in a machine on it |
| `oci pull REF NAME --size GIB [--label K=V]...` | `bottle-oci` (`bottle/oci`), and `bottle-build` | A registry's image unpacked onto a disk on nothing |

`build` and `oci pull` are for bottle and xtask to call, not for you.

Everything else is bottle's, and stays where you run it: features and what they're built from, checks
for newer packages, repos, credentials, threads, and `bottle serve`. Bottle decides what to build and
what's stale, and bottle-runner does it. The types of what they say to each other are in
`bottle-formats` (`vm/formats`), which is all of bottle-runner that bottle-engine and bottle link.
Nothing in `vm/` depends on builds or registries. `tests/boundary.rs` checks both.

`build` reads its steps on stdin, as a line of JSON, then the features directory, as a tar, so it's
the same here and over ssh. Each step has the whole environment it runs with. What the steps say is
on its stderr, and the disk it made on its stdout, as `disk ls --json` has it. A step can label the
disk with what it prints. Its stdin stays open until it's done. If it closes first, because you
pressed Ctrl-C or the connection dropped, the machine it was building in is deleted, and its disk.
If bottle-runner itself is killed, the next build there deletes them.

### Images

An image is a chain of disks, each what one build wrote on the one below it, its parent. A build
makes a disk on another, or a copy of one (an update), a machine with it at /, sends it the features
directory, runs the steps in it, and keeps the disk. A registry's image is pulled by the machine it's
for, with curl, and unpacked onto a disk on nothing. Only an image of one layer can be used, which
Debian's is. In an image of several, a layer can have marks that delete files of the layers below it,
and nothing here reads those. A feature can still delete what's below it, since overlayfs records that
on the build's own disk.

Each disk bottle builds has labels: what it was built from (`bottle.inputs`, a hash), the
environment a machine on it has (`bottle.env`), and on a package disk the packages it has and the
updates that were tried. A pulled disk has its image's environment (`oci.env`). A bottle's machine
has a disk of its own on the image's top disk, its root, and bottle gives it the environment and
what it runs as it makes it. There's no other record of images on a runner to keep in step.

`builds.rs` says which disks are needed, which are current (the newest built from what they'd be
built from now), and which nothing wants. Once something's been built, or a bottle is deleted,
bottle works out the images bottles made now would be on (`threads/wanted.rs`): each thread's that
isn't archived, its sidecar's, and each repo's next thread's, with the repo's settings and its own
feature at its default branch. A repo whose directory is gone wants nothing. Each feature is read
and hashed once, and each repo's own feature once a branch. It deletes bottle's disks on that runner
that no machine is on, none of those images is, and none of those is on. A paused thread whose image
is stale loses nothing by it: it'd be made on a new one. If a disk goes between bottle finding it
and making a machine on it, bottle looks again, once. Disks bottle-image built (labelled
`bottle.image`) are given these labels as bottle finds them, and used.

`cargo test -p bottle` has the unit tests and those that need nothing else; `cargo xtask test`
adds the rest, bottle driven as a person drives it, from outside
(`tests/`, sharing `tests/harness/`): each test runs `bottle` in a directory of its own,
with a repo to work in and a bottle home of its own (so a bottle serve of its own), against
stand-ins for what bottle runs, in `standin/` (bottle-standin, one program that's each by the name
it's run as):

- **bottle-runner**: its machines are directories, where what runs in a machine runs, its repos,
  home and mounts that directory's, so a thread's workspace is a real checkout, and a pause and
  resume real snapshots of it; what it was asked to do is in a JSON file a test reads.
- **ssh**: a runner is a home on this machine, each command run there, a forward a symlink, so a
  thread's bottle on a runner is tested end to end (`drone.rs`).
- **security**: the Keychain, as files.

`cargo xtask test --vm`, on a Mac or on Linux with KVM (a sidecar with nested virtualization, say), adds two that run real machines, on this checkout's bottle-runner
(its distribution, built first), and take minutes the first time, while they pull and build images:

- `tests/krun_contract.rs`: what bottle relies on bottle-runner for, asked as bottle asks it.
  Run it after changing bottle-runner, the agent or libkrun.
- `tests/end_to_end.rs`: a real thread, made and used through bottle and `bottle vm`, in its
  own `BOTTLE_VM_HOME` (`BOTTLE_E2E_HOME`, default `/tmp/bottle-e2e`).
