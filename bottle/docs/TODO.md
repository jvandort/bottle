# TODO

- **A spec without `claude` fails confusingly.** `bottle claude` then gets a
  plain shell: the session's command exits at once, and shpool starts a shell
  in its place when it's attached to. Say that the repo's spec has no
  `claude`, and how to add it.
- **What's in a thread's lane, in `bottle list`.** How far the agent's branches
  are ahead of your copy, and whether you've commits it hasn't seen. Both
  directions, because the loop has two.
- **Build a thread's and its sidecar's images in parallel.** Bottle makes the
  sidecar, building its image on its runner, and only then the thread's
  bottle, building its own. The builds don't depend on each other, so they
  could run at once, with logins checked first since they can ask. Two builds
  on the same runner would share the image's `.partial` in its store and race
  `remove_stale` (bottle/src/builds.rs), so that wants a build lock per runner
  first. Two builds would stream to one terminal, so prefix each line
  (`sidecar: `, `thread: `), or show one and log the other.
