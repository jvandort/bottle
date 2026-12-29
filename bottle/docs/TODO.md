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
  could run at once, with logins checked first since they can ask. On
  the same runner, both would build what they share (the base image, say), and
  the second to finish would use the first's, so building what's shared first
  saves that. Two builds would stream to one terminal, so prefix each line
  (`sidecar: `, `thread: `), or show one and log the other.
- **Start bottle serve's services when they're wanted.** A service could start
  on a bottle's first connection to its socket and stop again once idle, the
  way launchd and systemd activate sockets. The VM side would start a route's
  service when nothing answers its socket. For that, the policy would have to
  say how to start one without bottle-vm learning about bottle.
- **Hostnames, and bottles that reach each other.** Each bottle could be named
  `<name>.bottle.internal`, and a grant could name another bottle and the ports
  it may reach. The policy would route those names to a service in bottle
  serve that relays to that bottle through its agent, as ssh grants work today.
  Connections would only go where a grant allows. This would take over from
  the ssh service.
