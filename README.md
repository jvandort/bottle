# Bottle

*The perfect home for a genie.*

Bottle manages your streams of work as **threads**, giving coding agents root
permissions in **bottles**, sandboxed Linux VMs isolated from your machine and
credentials.

## Install

```sh
echo 'source /path/to/bottle/shell.sh' >> ~/.zshrc
```

That puts `bottle-vm`, `folio`, and `curate` on your `PATH`. It also wraps `folio`
in a shell function, so that folio can change the directory of your shell.

```sh
cd ~/path/to/repo
folio claude fix-flaky-test # Create a new thread or resume an existing one.
```

## Git

Each thread is given its own namespace in your git repo, keeping its branches
organized and separate from your own. You collaborate with agents through git,
using workflows you already know, and your own files on disk are never writable
by a bottle.

## Snapshots

When you're not working on a thread, `folio pause <thread>` snapshots its files,
branches, notes, and agent context and deletes its bottle. `folio claude <thread>`
resumes it in a new VM.
