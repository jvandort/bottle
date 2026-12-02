# TODO

Things noticed while using it, not built yet. Not in priority order.

## Packaging

- **`git curate`.** Git turns any `git-<name>` on `PATH` into a subcommand, and
  `git-curate` is free. Nothing creates that link yet; `bin/curate` is the
  plain one.

- **A branch named `curate` is currently fatal.** `start` refuses outright
  while one exists, because refs are paths and it rules out the whole
  `curate/*` namespace. That is one rule rather than an escape hatch, which is
  the right trade now. If it ever bites someone real, the fallback is to allow
  `--clean` to override it, or to put clean lines somewhere that cannot
  collide with a branch name at all -- `refs/curate/heads/*` rather than
  `refs/heads/curate/*`, at the cost of them not showing up in `git branch`.

## Conflicts

- **Reuse recorded resolutions.** The working line keeps moving, so the same
  fold gets retried and the same conflict resolved again. Resolutions are keyed
  by (base, ours, theirs), which is exactly what `git rerere` already caches.
  Deferred until the repetition was felt; it now has been.

- **`resolve` with no merge tool configured** writes the three sides and the
  marked-up file into `.git/curate/sessions/<clean>/fixup/stages/` and says
  where, and `--continue` now reads a hand edit back out of them. Opening
  `$EDITOR` on the marked-up file would still save a step.

## Resuming

- **A review cannot be restarted onto a clean line that already exists.**
  `start` refuses when the branch is there, which is right for a typo and
  wrong for picking a review back up after `drop`, or after state was damaged
  badly enough to throw away. There is no way back to a clean line that has
  commits on it, which is exactly the one worth keeping. `--clean` naming an
  existing branch, with the base read from it rather than asked for, is
  probably the shape.
