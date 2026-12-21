# Bottle

*The perfect home for a genie.*

Bottle manages your streams of work as **threads**, giving coding agents root
permissions in **bottles**, sandboxed Linux VMs isolated from your machine and
credentials.

## Install

```sh
echo 'source /path/to/bottle/shell.sh' >> ~/.zshrc
```

That puts `bottle`, `curate`, and `bottle-vm` on your `PATH`. It also wraps `bottle`
in a shell function, so that bottle can change the directory of your shell.

```sh
cd ~/path/to/repo
bottle claude fix-flaky-test # Create a new thread or resume an existing one.
```

## Git

Each thread is given its own namespace in your git repo, keeping its branches
organized and separate from your own. You collaborate with agents through git,
using workflows you already know, and your own files on disk are never writable
by a bottle.

## Snapshots

When you're not working on a thread, `bottle pause <thread>` snapshots its files,
branches, notes, and agent context and deletes its bottle. `bottle claude <thread>`
resumes it in a new VM.

## Coming from folio

bottle was called folio. Before you update, pause every thread with folio
(`folio pause <thread>`, the broker too) and stop `folio serve`. The first
`bottle` command then moves `~/.folio` into `~/.bottle`, copies your credentials
to the Keychain service `bottle`, and points your repos' lane remotes at the new
home. bottle-vm moves its own store into `~/.bottle/vm` the same way, on this
machine and on each runner. Both refuse, and say why, while anything could still
be using the old place. Open a new shell after updating, since `shell.sh` now
defines `bottle` rather than `folio`.
