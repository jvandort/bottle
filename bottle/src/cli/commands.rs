//! bottle's command line, as clap parses it.

use clap::{Arg, ArgAction, Command};

use bottle_engine::zones;

const PICK: &str = "choose one from a list";
const RUNNER_HELP: &str = "the runner to make its bottle on (default: the repo's, from `bottle configure`, else this machine)";

pub(super) fn thread_arg(optional: bool) -> Arg {
    let arg = Arg::new("thread").value_name("THREAD");
    if optional {
        arg.required(false).help(format!(
            "the thread, or ZONE/THREAD, another zone's (default: {PICK})"
        ))
    } else {
        arg.required(true)
            .help("the thread, or ZONE/THREAD, another zone's")
    }
}

pub(super) fn exec_and_cp(sidecar: bool) -> [Command; 2] {
    let (what, when) = if sidecar {
        ("the thread's sidecar", "while the thread runs")
    } else {
        (
            "the thread's bottle",
            "the thread brought to running first, as `bottle shell` does",
        )
    };
    let exec = Command::new("exec")
        .about(format!("run a command in {what}"))
        .long_about(format!(
            "Run a command in {what}, as genie, at its first mount, and exit with its status: {when}. Put -- \
             before the command if it takes options of its own."
        ))
        .arg(Arg::new("tty").short('t').action(ArgAction::SetTrue).help("give it a terminal"))
        .arg(thread_arg(false))
        .arg(
            Arg::new("argv")
                .value_name("COMMAND")
                .num_args(0..)
                .trailing_var_arg(true)
                .allow_hyphen_values(true)
                .help("the command, and its arguments"),
        );
    let cp = Command::new("cp")
        .about(format!("copy into or out of {what}"))
        .long_about(format!(
            "Copy a file or a directory as `cp -r` would: into DST if it's a directory, else as DST. THREAD:PATH \
             (or ZONE/THREAD:PATH, another zone's) is a path in {what} (a relative one from its first mount), \
             wherever it runs; any other is a path here: {when}."
        ))
        .arg(Arg::new("src").value_name("SRC").required(true).help("THREAD:PATH, ZONE/THREAD:PATH, or a path here"))
        .arg(Arg::new("dst").value_name("DST").required(true).help("THREAD:PATH, ZONE/THREAD:PATH, or a path here"));
    [exec, cp]
}

pub(super) fn configure_arguments(command: Command, runner_help: &'static str) -> Command {
    command
        .arg(
            Arg::new("feature")
                .long("feature")
                .value_name("FEATURE")
                .action(ArgAction::Append)
                .help("add a feature, optionally with options, e.g. jvm:version=21; one there already gets these options (repeatable)"),
        )
        .arg(
            Arg::new("no-feature")
                .long("no-feature")
                .value_name("FEATURE")
                .action(ArgAction::Append)
                .help("take a feature away, by its name alone, e.g. jvm; a thread's own only, as one the repo gives can't be (repeatable)"),
        )
        .arg(Arg::new("memory").long("memory").value_name("MEMORY").conflicts_with("no-memory").help(format!(
            "memory for each bottle, in M or G, e.g. 8G (default: {})",
            zones::DEFAULT_MEMORY
        )))
        .arg(Arg::new("no-memory").long("no-memory").action(ArgAction::SetTrue).help(
            "the memory it'd have without: the default, for the repo; the repo's, for a thread",
        ))
        .arg(
            Arg::new("disk")
                .long("disk")
                .value_name("PATH:SIZE")
                .action(ArgAction::Append)
                .help(
                    "a disk at PATH, as big as SIZE in G can be, e.g. /data:100G: a disk of the thread's own, kept \
                     on its runner, pauses included, until it's deleted; one there already gets this size, which \
                     only grows. / is its root, 64G unless it's given, e.g. /:100G (repeatable)",
                ),
        )
        .arg(
            Arg::new("no-disk")
                .long("no-disk")
                .value_name("PATH")
                .action(ArgAction::Append)
                .help(
                    "take the disk at PATH away; a thread's own only, as one the repo gives can't be. A thread \
                     that has one keeps it, until it's deleted. For /, the root's size it'd have without: the \
                     default, for the repo; the repo's, for a thread (repeatable)",
                ),
        )
        .arg(Arg::new("runner").long("runner").value_name("RUNNER").help(runner_help).conflicts_with("no-runner"))
        .arg(Arg::new("no-runner").long("no-runner").action(ArgAction::SetTrue).help(
            "the runner it'd have without: this machine, for the repo; the repo's, for a thread",
        ))
        .arg(
            Arg::new("nested-virtualization")
                .long("nested-virtualization")
                .value_name("true|false")
                .value_parser(clap::value_parser!(bool))
                .num_args(0..=1)
                .require_equals(true)
                .default_missing_value("true")
                .conflicts_with("no-nested-virtualization")
                .help(
                    "whether it can run VMs of its own, if where it runs can, which opens more of that machine's \
                     kernel to what's in it (alone, true)",
                ),
        )
        .arg(
            Arg::new("no-nested-virtualization")
                .long("no-nested-virtualization")
                .action(ArgAction::SetTrue)
                .help("what it'd have without: the default, false, for the repo; the repo's, for a thread"),
        )
}

pub(super) fn command() -> Command {
    let mut attaches = Vec::new();
    for (name, what) in [("claude", "Claude"), ("shell", "shell")] {
        attaches.push(
            Command::new(name)
                .about(format!("attach to a thread's {what}"))
                .long_about(format!(
                    "Attach to the thread's {what}, starting its bottle and the session if they've stopped, or \
                     starting the thread itself, as `bottle new` does, if there's none of that name and you agree \
                     (off a terminal, it's refused). Closing the terminal only detaches: what's running in it \
                     carries on."
                ))
                .arg(thread_arg(true))
                .arg(Arg::new("runner").long("runner").value_name("RUNNER").help(format!(
                    "{RUNNER_HELP}; a paused thread resumes there, and one taken over (its runner off) goes there"
                )))
                .arg(Arg::new("force").long("force").action(ArgAction::SetTrue).help(
                    "resume it even if another repo it works in isn't there: without that one, what the snapshot \
                     has of it kept",
                )),
        );
    }
    let mut sidecar = Command::new("sidecar")
        .about("a thread's sidecar: a bottle of its own on another runner, which the thread ssh-es to")
        .long_about(
            "A thread's sidecar: a bottle with a spec and runner of its own (a bigger machine, say), the thread's \
             repos and remotes, which the thread's bottle reaches as `ssh sidecar`. It's scratch: made and started \
             with the thread's bottle, and deleted with it, a pause included. A running thread \
             given one has it at once. A change to one that's there comes as it's stopped and started, if it's \
             of its memory or nested virtualization, else when it's paused and resumed.",
        )
        .subcommand_required(true)
        .subcommand(
            configure_arguments(
                Command::new("configure")
                    .about("what the repo's threads' sidecars have, or with THREAD, what its own has")
                    .override_usage("bottle sidecar configure [THREAD] [OPTIONS]")
                    .long_about(
                        "What the sidecars of the repo's threads have, over what a new one does (no features, and \
                         2G of memory): shown without options, changed with them. With THREAD, its own, over the \
                         repo's, as `bottle configure THREAD` does the thread. A thread has a sidecar only once \
                         it's given one, by this or by `add`, with a runner of its own or the repo's for them. \
                         Bottle checks the spec before it's saved.",
                    )
                    .arg(Arg::new("thread").value_name("THREAD").help(
                        "the thread whose sidecar to configure, or ZONE/THREAD, another zone's (default: all the \
                         repo's)",
                    )),
                "the runner it's made on (`bottle runner ls` lists them)",
            )
            .mut_arg("no-runner", |a| {
                a.help("the runner it'd have without: none, for the repo; the repo's, for a thread")
            }),
        )
        .subcommand(
            Command::new("add")
                .about("give the thread a sidecar, as the repo's threads' are configured")
                .arg(thread_arg(false)),
        )
        .subcommand(Command::new("remove").about("take the thread's sidecar away").arg(thread_arg(false)))
        .subcommand(
            Command::new("stop")
                .about("stop the thread's sidecar alone, keeping its disk")
                .long_about(
                    "Stop the VM of the thread's sidecar, giving back its memory, while the thread runs on. Its \
                     disk is kept; what was running in it is lost. It stays stopped until `bottle sidecar start`, \
                     a `bottle sidecar` command that runs in it, or the thread's own next start.",
                )
                .arg(thread_arg(false)),
        )
        .subcommand(
            Command::new("start")
                .about("start the running thread's sidecar, with the memory it's now configured to have")
                .arg(thread_arg(false)),
        )
        .subcommand(
            Command::new("shell")
                .about("a shell in the running thread's sidecar, at its repo, for as long as you're in it")
                .arg(thread_arg(false)),
        );
    for c in exec_and_cp(true) {
        sidecar = sidecar.subcommand(c);
    }
    let [exec, cp] = exec_and_cp(false);
    Command::new("bottle")
        .about("Threads of work in bottles: each one a bottle, a lane for its commits, and Claude.")
        .long_about(
            "Threads of work in bottles: each one a bottle, a lane for its commits, and Claude.\n\nWith no \
             command, a TUI of your repos and their threads: what threads propose to the notes they share, \
             waiting for your review, the notes themselves, and each thread's branches. \
             In a repo it starts in that repo's view, elsewhere in the global one. Without a \
             terminal, the view it would start in, listed.",
        )
        .subcommand(
            Command::new("new")
                .about("start a thread")
                .long_about(
                    "Start a thread in the repo you're in: a bottle for it, and a lane for its commits, fetched from \
                     the remote bottle/THREAD. Then `bottle claude THREAD` or `bottle shell THREAD` to work in it.",
                )
                .arg(
                    Arg::new("thread")
                        .value_name("THREAD")
                        .required(true)
                        .help("its name: lowercase words joined by '-', e.g. fix-flaky-test; or ZONE/THREAD, in another zone"),
                )
                .arg(
                    Arg::new("from")
                        .long("from")
                        .value_name("BRANCH")
                        .help("the branch to start from (default: origin's default branch)"),
                )
                .arg(Arg::new("runner").long("runner").value_name("RUNNER").help(RUNNER_HELP)),
        )
        .subcommands(attaches)
        .subcommand(exec)
        .subcommand(cp)
        .subcommand(
            Command::new("stop")
                .about("stop a thread's bottle, keeping its disk")
                .long_about(
                    "Stop the VM of the thread's bottle, and its sidecar's, giving back their memory. Everything \
                     on their disks is kept, installed packages and build output too; only running processes are \
                     lost. Its agent isn't asked to get ready, and carries on with its conversation. No snapshot \
                     is taken. It stays stopped until a command for it: `bottle start`, or one that starts it \
                     first, as `bottle claude` does.",
                )
                .arg(thread_arg(true)),
        )
        .subcommand(
            Command::new("start")
                .visible_alias("resume")
                .about("start a stopped thread or resume a paused one, without attaching")
                .long_about(
                    "Bring the thread to running without attaching to it: its bottle started, if it's stopped, or \
                     resumed from its snapshot in a new one, if it's paused. Nothing runs in it, Claude included, \
                     until `bottle claude` or `bottle shell`.",
                )
                .arg(thread_arg(true))
                .arg(Arg::new("runner").long("runner").value_name("RUNNER").help(format!(
                    "{RUNNER_HELP}; a paused thread resumes there, and one taken over (its runner off) goes there"
                )))
                .arg(Arg::new("force").long("force").action(ArgAction::SetTrue).help(
                    "resume it even if another repo it works in isn't there: without that one, what the snapshot \
                     has of it kept",
                )),
        )
        .subcommand(
            Command::new("pause")
                .about("snapshot a thread and delete its bottle")
                .long_about(
                    "Snapshot the thread -- its workspace, every branch and stash, uncommitted changes, and \
                     Claude's conversation -- and delete its bottle. Only running processes are lost. Its agent \
                     is asked first to get ready, and the snapshot waits for it to say it is; --force doesn't \
                     ask. `bottle claude` or `bottle shell` resumes it, in a new bottle made from the repo's spec \
                     as it is then.",
                )
                .arg(thread_arg(true))
                .arg(
                    Arg::new("force")
                        .long("force")
                        .action(ArgAction::SetTrue)
                        .help("don't ask the agent to get ready: snapshot it as it is"),
                ),
        )
        .subcommand(
            Command::new("rename")
                .about("rename a paused thread")
                .long_about(
                    "Rename a thread: its record, its lane, and the bottle/THREAD remote, which your branches \
                     tracking it follow. Its branches keep their names. A thread with a bottle is paused first: \
                     `bottle pause THREAD`.",
                )
                .arg(thread_arg(false))
                .arg(
                    Arg::new("new")
                        .value_name("NEW")
                        .required(true)
                        .help("its new name: lowercase words joined by '-'"),
                ),
        )
        .subcommand(
            Command::new("archive")
                .about("put a paused thread away")
                .long_about(
                    "Archive a paused thread you think you're done with, keeping all of it: its snapshot, notes, \
                     and lane. It's left out of everything after: the TUI but for its Archived section, and every command that takes a thread. Its bottle/THREAD remote goes, so a fetch \
                     of every remote leaves it alone, and comes back when it's unarchived. Its proposals to the \
                     shared notes stay. A new thread can't take its name. A thread with a bottle is paused \
                     first, if you say so on a terminal, as `bottle pause THREAD` does.",
                )
                .arg(thread_arg(true)),
        )
        .subcommand(
            Command::new("unarchive")
                .about("bring an archived thread back")
                .long_about(
                    "Bring an archived thread back as it was, paused: its bottle/THREAD remote, and the upstreams \
                     of your branches that tracked it.",
                )
                .arg(Arg::new("thread").value_name("THREAD").required(true).help("the archived thread, or ZONE/THREAD, another zone's")),
        )
        .subcommand(
            Command::new("delete")
                .about("delete a thread")
                .long_about(
                    "Delete a thread: its bottle, its lane and the bottle/THREAD remote, its notes, and what bottle \
                     knows about it. Says first what that would lose, and asks you to type the thread's name. An archived \
                     thread is deleted too, by its name.",
                )
                .arg(thread_arg(true))
                .arg(
                    Arg::new("yes")
                        .long("yes")
                        .action(ArgAction::SetTrue)
                        .help("don't ask (needed without a terminal)"),
                ),
        )
        .subcommand(configure_arguments(
            Command::new("configure")
                .about("the spec, runner, and other repos of the repo's threads, or of one thread")
                .override_usage("bottle configure [THREAD] [OPTIONS]")
                .long_about(
                    "The repo's spec and runner, or, given a thread, the thread's: shown without options, changed \
                     with them. Bottle checks a spec before it's saved. A thread has the repo's, but for what it's \
                     given of its own: features it adds or gives other options (it can't take away one the repo \
                     gives), permissions it adds, and its memory, disk, runner and nested virtualization, each shown as overridden. \
                     Each --no-... takes its override away, and it has the repo's again. A thread's memory and nested virtualization change as it's stopped and started, and anything else in its next bottle; one already running keeps what \
                     it has, and one on a runner is paused to move.",
                )
                .arg(
                    Arg::new("thread")
                        .value_name("THREAD")
                        .help("the thread to configure, or ZONE/THREAD, another zone's (default: the zone you're in)"),
                )
                .arg(Arg::new("git").long("git").value_name("PATH").action(ArgAction::Append).help(
                    "another repo the repo's threads, or the one given, work in too, beside it in their bottles, \
                     by its name; one that has moved, where it is now (repeatable)",
                ))
                .arg(Arg::new("no-git").long("no-git").value_name("NAME").action(ArgAction::Append).help(
                    "take another repo away by its name; threads that have it \
                     keep it, so it can't be taken from a thread (the repo only; repeatable)",
                ))
                .arg(Arg::new("permission").long("permission").value_name("PERMISSION").action(ArgAction::Append).help(
                    "let the agent do more: list-bottles, to list the running threads, and message-any, to send \
                     them messages, both only of repos at this one's directory or beneath it (repeatable)",
                ))
                .arg(Arg::new("no-permission").long("no-permission").value_name("PERMISSION").action(ArgAction::Append).help(
                    "take a permission away; a thread's own only, as one the repo gives can't be (repeatable)",
                )),
            "the runner bottles are made on (`bottle runner ls` lists them; `local`: this machine; default: the \
             repo's, else this machine)",
        ))
        .subcommand(sidecar)
        .subcommand(
            Command::new("broker")
                .about("the broker: the thread that talks to the others, and keeps the notes")
                .long_about(
                    "The broker: one thread outside your repos, whose agent talks to the others' and keeps a \
                     long-term memory of it all, as notes in its vault, an Obsidian vault bottle owns. `claude` (the \
                     default) and `shell` attach to it, starting it if need be; `pause` pauses it, as `bottle pause` \
                     does a thread; `notes` opens its vault in Obsidian.",
                )
                .arg(
                    Arg::new("command")
                        .default_value("claude")
                        .value_parser(["claude", "shell", "pause", "notes"])
                        .help("what to do (default: claude)"),
                ),
        )
        .subcommand(
            Command::new("zone")
                .about("directories with threads: each repo's, and any you make")
                .long_about(
                    "A zone is a directory with threads, and the settings and notes they share. Each repo \
                     is one, with nothing to make. Any other directory is one once you `init` it, such as one \
                     that holds repos, for threads that work across them. A command is of the repo it's run \
                     in, else of the nearest zone at or above the directory it's run in.",
                )
                .subcommand_required(true)
                .subcommand(
                    Command::new("init")
                        .about("make a directory a zone")
                        .arg(
                            Arg::new("dir")
                                .value_name("DIR")
                                .help("the directory (default: the one you're in)"),
                        )
                        .arg(
                            Arg::new("name")
                                .long("name")
                                .value_name("NAME")
                                .help("what it's called (default: as the directory, or the repo there)"),
                        ),
                )
                .subcommand(
                    Command::new("list")
                        .visible_alias("ls")
                        .about("every zone bottle has state for, wherever you are"),
                )
                .subcommand(
                    Command::new("remove")
                        .visible_alias("rm")
                        .about("forget a zone, and its settings")
                        .long_about(
                            "Forget a zone, and its settings. One with threads, archived ones too, or with \
                             notes, is refused: delete those first. The directory itself isn't touched.",
                        )
                        .arg(
                            Arg::new("zone")
                                .value_name("ZONE")
                                .required(true)
.help("its name, key or whole path, as `zone ls` shows them"),
                        ),
                ),
        )
        .subcommand(
            Command::new("serve")
                .about("what bottles' machines route to bottle: their git, credentials, ssh and messages")
                .long_about(
                    "Start or stop bottle serve, which answers what bottles' machines route to it, on sockets in \
                     $BOTTLE_HOME/services, one for each service: git (their repos' remotes), messages between \
                     bottles, the bottles running, ssh to bottles, and credentials' hosts. bottle starts it when it's needed; its log is \
                     $BOTTLE_HOME/logs/serve.log.",
                )
                .subcommand_required(true)
                .subcommand(
                    Command::new("start").about("start it in the background").arg(
                        Arg::new("foreground")
                            .long("foreground")
                            .action(ArgAction::SetTrue)
                            .help("run it in this process instead"),
                    ),
                )
                .subcommand(
                    Command::new("restart").about("stop it and start it again, as this bottle").arg(
                        Arg::new("if-running")
                            .long("if-running")
                            .action(ArgAction::SetTrue)
                            .help("only if it's running: a build that changed bottle runs this"),
                    ),
                )
                .subcommand(Command::new("stop").about("stop it; bottles' machines go on, but for what they route")),
        )
        .subcommand(
            Command::new("auth")
                .about("credentials: set once; bottles get those their features need")
                .subcommand_required(true)
                .subcommand(Command::new("list").about("list credentials features declare, and which are set"))
                .subcommand(
                    Command::new("set")
                        .about("store a credential in the Keychain, read from stdin")
                        .long_about(
                            "Store a credential in the Keychain, read from stdin (asked for, unechoed, on a \
                             terminal): `claude setup-token` makes claude's.",
                        )
                        .arg(
                            Arg::new("name")
                                .value_name("CREDENTIAL")
                                .required(true)
                                .help("the credential, e.g. claude"),
                        ),
                )
                .subcommand(
                    Command::new("remove").visible_alias("rm").about("remove a stored credential").arg(
                        Arg::new("name")
                            .value_name("CREDENTIAL")
                            .required(true)
                            .help("the credential, e.g. claude"),
                    ),
                ),
        )
        .subcommand(
            Command::new("vm")
                .about("bottle-runner: this machine's machines, or a runner's (--runner RUNNER), as bottle makes them")
                .long_about(
                    "Run bottle-runner, which runs every bottle's VM, its machine, with these arguments: `bottle vm ls`, \
                     `bottle vm start MACHINE`, `bottle vm stop MACHINE`, `bottle vm shell MACHINE`, `bottle vm exec MACHINE -- COMMAND`, and \
                     the rest (`bottle vm` alone lists them). Here it's $BOTTLE_RUNNER, else the one beside bottle, else the one \
                     on PATH. `bottle vm --runner RUNNER ...` runs runner RUNNER's, as if you ran it there.",
                )
                .disable_help_flag(true)
                .arg(
                    Arg::new("arguments")
                        .value_name("...")
                        .num_args(0..)
                        .trailing_var_arg(true)
                        .allow_hyphen_values(true),
                ),
        )
        .subcommand(
            Command::new("disk")
                .about("bottle-runner's disks: this machine's, or a runner's (--runner RUNNER)")
                .long_about(
                    "Run bottle-runner's disk command: `bottle disk ls` lists every disk, the disk it's on \
                     (its parent), the machine that has it mounted and where, its size, and what it takes \
                     up. `bottle disk create|label|grow|rm|send|receive` are the rest. \
                     `bottle disk --runner RUNNER ...` runs runner RUNNER's, as if you ran it there.",
                )
                .disable_help_flag(true)
                .arg(
                    Arg::new("arguments")
                        .value_name("...")
                        .num_args(0..)
                        .trailing_var_arg(true)
                        .allow_hyphen_values(true),
                ),
        )
        .subcommand(
            Command::new("runner")
                .about("the other machines bottle makes bottles on: add|ls|rm|ssh|check|detach|attach")
                .long_about(
                    "The other machines bottle makes bottles on, over ssh (`bottle runner add NAME --ssh DESTINATION`, \
                     `ls`, `rm NAME`, `ssh NAME [COMMAND]`, `check NAME|DESTINATION`, `detach NAME [--offline]`, \
                     `attach NAME`). A runner bottle has bottles on is removed only once they're deleted.",
                )
                .subcommand_required(true)
                .subcommand(
                    Command::new("add")
                        .about("check a machine, and add it as a runner")
                        .arg(runner_arg("NAME", "what to call it"))
                        .arg(
                            Arg::new("ssh")
                                .long("ssh")
                                .value_name("DESTINATION")
                                .required(true)
                                .help("where ssh reaches it: a Host of ~/.ssh/config, or user@host"),
                        ),
                )
                .subcommand(
                    Command::new("ls")
                        .visible_alias("list")
                        .about("each runner, how it is, and what's on it")
                        .arg(json_arg()),
                )
                .subcommand(
                    Command::new("rm")
                        .about("forget a runner bottle has no bottles on")
                        .arg(runner_arg("NAME", "the runner")),
                )
                .subcommand(
                    Command::new("ssh")
                        .about("ssh to a runner, on the connection bottle keeps to it")
                        .arg(runner_arg("NAME", "the runner"))
                        .arg(
                            Arg::new("command")
                                .value_name("COMMAND")
                                .num_args(0..)
                                .trailing_var_arg(true)
                                .allow_hyphen_values(true)
                                .help("what to run there (default: a shell)"),
                        ),
                )
                .subcommand(
                    Command::new("check")
                        .about("what a machine is, and what it lacks to be a runner")
                        .arg(runner_arg("NAME|DESTINATION", "a runner, or where ssh reaches a machine"))
                        .arg(json_arg()),
                )
                .subcommand(
                    Command::new("detach")
                        .about("get a runner ready to be turned off: its threads paused, the rest stopped")
                        .arg(runner_arg("NAME", "the runner"))
                        .arg(
                            Arg::new("offline")
                                .long("offline")
                                .action(ArgAction::SetTrue)
                                .help("it's off already: ask it nothing"),
                        ),
                )
                .subcommand(
                    Command::new("attach")
                        .about("use a detached runner again, once it answers")
                        .arg(runner_arg("NAME", "the runner")),
                )
                .subcommand(
                    Command::new("home")
                        .about("its user's home there")
                        .hide(true)
                        .arg(runner_arg("NAME", "the runner")),
                ),
        )
}

/// A runner command's runner.
fn runner_arg(value: &'static str, help: &'static str) -> Arg {
    Arg::new("runner")
        .value_name(value)
        .required(true)
        .help(help)
}

fn json_arg() -> Arg {
    Arg::new("json")
        .long("json")
        .action(ArgAction::SetTrue)
        .help("as JSON")
}
