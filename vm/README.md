# Bottle

*The perfect home for a genie.*

Bottle manages sandboxed Linux VMs for coding agents, on macOS, or on a Linux machine of yours
over ssh. Let the agent run with full permissions inside. Take back only the commits you want.

- **A real VM per bottle.** Its own kernel, via [libkrun](https://github.com/containers/libkrun),
  with everything it needs already installed. Starts in well under a second, and bottles on the
  same image share it on disk and in your Mac's memory.
- **Your repo, live — and nothing else of yours.** The bottle checks out your history from a
  read-only mount of the repo's git objects, and fetches your upstream through your Mac. Your
  working copy, and the rest of your machine, are never mounted.
- **Git in, git out.** The repo is mounted read-only, and the bottle is served the git remotes
  it's given. One that takes pushes writes its own [namespace](https://git-scm.com/docs/gitnamespaces)
  and nothing else, can't touch your branches, and can't rewrite what you've already read.
- **Network on a leash.** No proxy to configure: every connection a bottle opens is made from
  your machine (a drone's, from its runner), decided by its machine's policy, so a bottle gets your
  VPN routes but not your local network, even as root.
- **Credentials that stay on your machine.** A feature can name the hosts its token belongs to, and
  bottle attaches it there. The bottle never holds the token.
- **On another machine, too.** Add a Linux machine you reach over ssh as a *runner*, and a
  bottle there, a *drone*, works as one here does: its pushes, credentials and messages go
  through your Mac, which stays the one place your repo and tokens are.
- **Composable features.** `tools`, `jvm`, `python`, `cc`, `rust`, `chromium`, `claude`, `github`, `teamcity`, `develocity`, in the
  [Dev Container feature](https://containers.dev/implementors/features/) format, chosen in a spec
  file. Images are prebuilt, and rebuilt when they go stale.
- **No setup.** Installs what it needs on first use, and asks first. No Docker, no sudo, just
  Rust and Xcode's command line tools.

## What a bottle is for

A bottle contains an agent's **mistakes**. A stray `rm -rf`, a bad merge, a build script that
rewrites a home directory, an agent that wanders out of its repo: none of it reaches your machine,
your other projects, or your branches. That's the boundary bottle is built to hold, and it holds
it without you watching.

A bottle is **not** a box for a hostile agent. Egress allows any public destination, so anything
inside a bottle — the repo, and anything you put there — can leave. Treat a bottle's contents as
the agent's to read and to send: don't put a secret in one you wouldn't hand to the agent
directly. Credentials bottle manages stay out of the bottle: bottle serve attaches them (see
[bottle's Credentials](bottle/README.md#credentials)), so they're never there to leave, though the
bottle can still spend them against the hosts they're attached to.

## Quick start

Bottle is the sandbox. To work in one -- a line of work with its own lane of branches, an agent
running in a session you can detach from, and pause and resume -- use [bottle](bottle/README.md), which makes
bottles for you:

```sh
cd ~/path/to/foo
bottle configure --feature claude
bottle agent fix-it        # A thread: a bottle, a lane for its commits, and Claude in it
```

bottle-vm runs every bottle's VM, its *machine*. It's a library in bottle-runner, the program bottle
runs where its machines are, which also [builds images](../bottle/README.md#bottle-runner). You reach
it through bottle, as `bottle vm`.
`bottle vm ls` lists this machine's machines (a thread's say which, as a label), and
`bottle vm shell MACHINE` opens a shell in one. A runner's are its own bottle-runner's, which
bottle runs there, and so does `bottle vm --runner RUNNER ...`. Disks are `bottle disk`, a group of
commands of their own (bottle-runner's `disk`).

## Prerequisites

- macOS on Apple silicon
- [Rust](https://rustup.rs), with the musl target for the VMs' agent
  (`rustup target add aarch64-unknown-linux-musl`), and Xcode's command line
  tools

Bottle builds bottle-runner, which runs its VMs, from this repo (`cargo xtask
dist`, into `target/dist`) when it's missing or its sources have changed;
`BOTTLE_RUNNER` names another to use instead.

bottle-runner is built for Linux too, x86_64 and arm64, static, so it runs on any
distribution: what [bottle](bottle/README.md#runners) copies to a runner, the
other machines it makes bottles on, where it's all there is of bottle. Your
Mac builds Linux's in a Linux VM of its own bottle-runner, whenever it builds its
own (in a checkout, `bin/bottle` does; the first time takes a while).

## Commands

bottle-runner's `vm` commands take this machine's machines, by their names, and its `disk` commands
its disks. Bottles -- a machine with a repo, served its remotes, its features and credentials -- are
[bottle](bottle/README.md)'s, one for each thread (and its sidecar), as are credentials, features,
`bottle serve`, and runners: other machines, where bottle runs their bottle-runner over ssh.

| Command | |
| --- | --- |
| `bottle vm ls` / `status MACHINE` | List machines, and their state |
| `bottle vm shell MACHINE` | Open a shell in a machine, at its workdir |
| `bottle vm exec MACHINE` | Run one command in a machine |
| `bottle vm cp SRC DST` | Copy into, out of, or between machines |
| `bottle vm start` / `stop MACHINE` | Start or stop a machine |
| `bottle vm create` / `configure` / `delete MACHINE` | A machine itself, as bottle makes one |
| `bottle disk ls` / `create` / `label` / `grow` / `rm` / `send` / `receive` | Disks, each on its parent if it has one, mounted in machines |

<details>
<summary><b>Full reference</b> — every command, its arguments and its rules.</summary>

### `bottle vm shell MACHINE`

Opens a login shell in the machine, at its workdir, as its user (a bottle's:
its first repo, as `genie`), starting it if it's stopped and it has its
network. `MACHINE` is its name as `bottle vm ls` has it.

### `bottle vm exec MACHINE [--if-running] [-t] [-u USER] [-w DIR] [-e NAME=VALUE]... [--] COMMAND [ARG]...`

Runs one command in the machine, as `shell` does, and exits with its status.
Put `--` before the command if it takes options of its own; `-t` gives it a
terminal.

```sh
bottle vm exec foo -- claude -p 'fix the failing test'
bottle vm exec foo -- cat /workspace/report.json | jq .failures
```

### `bottle vm cp SRC DST`

Copies SRC, a file or a directory, to DST, as `cp -r` would: into DST if it's
a directory, else as DST. `MACHINE:PATH` is a path in that machine (a relative
one is from its workdir); any other is a path here (`./a:b` is one). One side at least is in a machine: out of one, into
one, or between two, by way of this machine. A machine must be running: `cp`
starts none. Tar packs it on one side and unpacks it on the other, as the
machine's user there, and this machine's tar, which keeps it to where it's
unpacked, here. Either way it's unpacked beside DST first, so a copy that
fails leaves DST as it was.

```sh
bottle vm cp foo:build/reports/tests .
bottle vm cp ./fixtures foo:/workspace/src/test/
bottle vm cp foo:build/libs/app.jar bar:
```

### `bottle vm start MACHINE` / `bottle vm stop MACHINE`

Starts or stops a machine's VM, without bottle: what its policy routes to
bottle serve is refused while it isn't running. Stopping keeps its disk.

### A machine's network

A machine decides each TCP connection the bottle opens itself, by the network
policy it was made with (`network.json` in its directory): public destinations
go straight there; private addresses are refused, but for a name allowed
private; and what the policy routes (bottle's: its services by name, ssh to other
bottles, and credentials' hosts) goes to the unix socket it names, after a
PROXY protocol header saying where it was going and from which machine. A
refused connection is reset, and logged in the machine's `boot.log`. A
bottle's names are looked up by the machine it runs on, with its resolver, as
they're asked; a bottle has no UDP or IPv6. A machine starts with nothing but
its name: `bottle vm start MACHINE` needs nothing else, and what it routes is
refused while nothing answers there.

For the hosts its policy routes by name and caches over https, a machine's
TLS is taken off with a CA of its own, made in `~/.bottle/vm/krun/ca/<machine>`
as it starts. Its certificate is given to the bottle at `/run/bottle/ca.crt`,
on `/run`'s tmpfs, as it boots, for the image to trust: bottle's base image
puts it in its trust store as it starts (whose bundle `NODE_EXTRA_CA_CERTS`
names, for Node tools). bottle waits for that before it runs anything in a
bottle it has started. A machine with no such hosts has none. The CA carries a name constraint
permitting only those hosts, which the bottle's own TLS clients enforce: a
certificate for any other site is refused, whoever signs it. A constraint on a
host also covers the names below it (`github.com` covers `gist.github.com`);
that is how X.509 name constraints work. The keys never leave the machine the
bottle runs on, that machine never trusts any of them, and deleting the
machine removes them.

**The HTTP cache.** Every bottle starts from its image, so a build in a new
one downloads every dependency again. A feature can name hosts whose
downloads are kept: bottle-vm, which carries the bottle's connections,
terminates the bottle's TLS to them with the machine's CA (above), and answers a GET or HEAD from
`~/.bottle/vm/cache/http/<host>/<path>` when it has the file, for every bottle.
Only whole 200s are kept, without headers (a hit has no `Content-Type`), unless
the server marks them `no-store`, `no-cache` or `private`, from GETs with no query, range,
`Authorization` or cookie, and bottle-vm fetches them with a request of its own,
following redirects, so a file is the same whoever asked first. Anything else
goes to the host as it was sent, but that a cached host's cookies are never
passed on: a bottle that sent one back would never be answered from the
cache. A kept file is never refreshed, so a feature
excludes the paths a host changes, such as an index of a package's versions; a request
with `Cache-Control: no-cache` fetches it again. A file no bottle has used for
a week is removed, when a bottle starts and every 6 hours while it runs; delete
the directory to empty it sooner. bottle-vm logs each request to a cached host
in the machine's `boot.log` (`~/.bottle/vm/krun/machines/<machine>/boot.log`), and
whether it was a `hit`, `stored`, or `passed` on.

**apt's packages are kept too**, with nothing for a feature to name: bottle
tells each machine's policy Debian's repositories and those features declare, and
bottle-vm keeps their packages (each repository's `.deb` files, whose names carry their versions;
never its indexes), for every image built and every bottle, whatever the
server says about keeping them, since apt checks each against the signed
index. Debian's are asked over plain http, which bottle-vm answers without
terminating anything and fetches over https. An https repository is
answered behind the machine's CA, as any cached host is. A build's apt step
trusts it for those hosts alone, and it isn't in the image.

**Disks.** A disk is an ext4 filesystem in a sparse file, `~/.bottle/vm/disks/NAME.ext4`, with what's
known of it beside it in `NAME.json`. The store of disks is bottle-disk's (`vm/disk/src/store.rs`),
which knows nothing of machines. bottle-runner's `disk` commands are its own, told by bottle-vm which
disks its machines have mounted. What changes a disk locks the store (`Store::lock`) before it asks
that, as making a machine does, so no disk goes from under one.

- A disk may have a **parent**. Then what's on it was written over its parent's **chain** (the
  parent, its parent, and so on), as overlayfs's upper, and it only means something on top of
  them. `disk create NAME --size GIB --parent DISK` makes one.
- **Labels** are a disk's maker's, kept and moved with it, and never read by bottle-vm.
- A machine mounts disks at paths (`create NAME --disk DISK:/ --disk DISK:/data`). The one at `/`
  is its root, and only that one can have a parent: its chain is attached read-only under it.
  A machine makes no disk and deletes none. Its disks are there before it and after it.
- One machine at a time has a disk mounted. A disk with children never changes, so no machine can
  mount it, and it isn't grown, renamed, or deleted. `disk rm` refuses one a machine has mounted.
- `disk label NAME K=V... [--unset K]...` changes a disk's labels.

An **image** is bottle's, not bottle-vm's: a chain of disks bottle built and labelled (see
[bottle's Images](../bottle/README.md#images)).

A disk's size is how big it can grow, and it takes up only what's written to it. The guest mounts
every read-write disk with `discard`, so what's deleted is given back as it goes, and trims it as
it's mounted and as the machine stops. `disk grow` makes a disk bigger, and the guest grows its
filesystem the next time it mounts it. It never shrinks. `disk send NAME` writes a disk as a stream
of what has data, and `disk receive NAME` checks that stream whole and makes a disk
from it. bottle moves a thread's disks between runners that way. A disk isn't sent while a running
machine has it, and a machine doesn't start while its disk is being copied or sent. `disk ls` says
each disk's parent, the machine that has it mounted and where, its size, and what it
takes up here.

</details>

## Development

The tests are Rust's. `cargo test` runs those that need nothing but their own
package, once libkrun's made (below). The rest run another package's program
(the agent, bottle-runner, bottle, bottle's stand-ins), which cargo doesn't hand a
test; `cargo xtask test` builds those first and runs them all:

```sh
cargo xtask test                  # everything that runs here
cargo xtask test --root           # Linux: and those that need root (they stack disks
                                  # with loop devices, in namespaces), as root, built as you
cargo xtask test --vm             # a Mac, or Linux with KVM: and bottle's with real VMs (minutes, the first time)
cargo xtask test -- -p bottle      # cargo test's own arguments, after --
cargo xtask test --fail-fast       # stop at the first test binary that fails (by default, all run)
```

libkrun is upstream's release, pinned in `xtask/src/libkrun.rs`, with this
repo's patches, `xtask/libkrun/*.patch`, until upstream has them. The
workspace takes it from `.libkrun`, which `cargo xtask libkrun` makes (a clone,
the patches applied by `git am`), and makes again when the pin or a patch
changes; cargo can't load the workspace before it's there. `cargo xtask dist`
and `cargo xtask test` make it first, as does `bin/bottle`. A
patch is worked on in `.libkrun`, a commit there, then written back with `git
format-patch --zero-commit --no-signature -o ../xtask/libkrun v2.0.0`. Each
patch is an upstream pull request's commit, ported to the release, its message
naming the request: it goes when a release has it.

`bin/bottle`, a shell script, builds bottle-runner from the
checkout first when its sources have changed since it was (`libexec/bottle-runner-build`:
a hash of their contents, `sha256sum`'s, against the one the last build left,
then one `cargo xtask dist` for every distribution whose sources differ,
which builds and copies only what's changed: this machine's and the ones
runners take, on a Mac Linux's two, by one cargo in a Linux VM, and on Linux
the other architecture's, by the same cargo as its own, with Debian's cross
gcc), then runs bottle with `BOTTLE_RUNNER` naming it. It
builds bottle too, the same way (`libexec/bottle-build`, its own sources' hash).
Nothing else builds them: bottle runs `$BOTTLE_RUNNER`, else the `bottle-runner` beside it, else
the one on `PATH`. bottle's tests,
the suites that drive bottle-runner from bottle's side among them, are in
[bottle](bottle/README.md#development).
