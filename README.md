# bottle

Three tools for working with coding agents. Each has a README of its own.

- **[bottle](vm/README.md)** gives an agent a sandboxed Linux VM, on your Mac or
  on a Linux machine of yours over ssh.
- **[folio](folio/README.md)** gives it a thread, one line of work in one repo,
  with a bottle to work in and a lane in your repo for its commits.
- **[curate](curate/README.md)** reviews a branch on a line of its own, using
  the git tools you already know.

## Install

You need Rust (through [rustup](https://rustup.rs)) and git. On a Mac you also
need Xcode's command line tools. Clone this repo, then add one line to your
`~/.zshrc` (or `~/.bashrc`), with the path to your clone:

```sh
source ~/src/bottle/bin/shell.sh
```

That puts `bottle`, `folio`, and `curate` on your `PATH`. Each is a shim that
builds its program from the checkout when the sources have changed, then runs
it, so `git pull` is the upgrade. The first run of each builds it, which takes
a while.

It also wraps `folio` in a shell function, so that folio's menu can leave you
in the directory you picked. A program can't change the directory of the shell
that started it, so the function does it once folio has gone. Sourcing the
file doesn't run anything, so new shells start as fast as before.
