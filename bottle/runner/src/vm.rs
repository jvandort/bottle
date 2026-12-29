//! `vm ...`: bottle-vm's machines, by name, each command's first argument:
//!
//!     bottle-runner vm create NAME --disk DISK:/ [--disk DISK:TARGET]... [--cpus N] [--mem MIB]
//!                             [-v SOURCE:TARGET[:ro|:rw]]...
//!                             [-e NAME=VALUE]... [--user USER]
//!                             [--workdir DIR] [--label NAME=VALUE]...
//!                             [--network FILE|-] [--nested] [-- COMMAND [ARG]...]
//!     bottle-runner vm start NAME [--net-direct]
//!     bottle-runner vm stop NAME
//!     bottle-runner vm status NAME [--json]
//!     bottle-runner vm exec NAME [--if-running] [-t] [-u USER] [-w DIR] [-e NAME=VALUE]... [--] COMMAND [ARG]...
//!     bottle-runner vm shell NAME
//!     bottle-runner vm configure NAME [--network FILE|-] [--mem MIB] [--nested|--no-nested]
//!     bottle-runner vm delete NAME [-f]
//!     bottle-runner vm ls [--json]
//!     bottle-runner vm info --json
//!     bottle-runner vm cp SRC DST
//!
//! What a machine is, its disks, and its network are bottle-vm's (machine). COMMAND, if there's one,
//! is started at each start, with what -e gives, as everything in the machine has. Mounts are
//! read-only, unless one says :rw. It has all of this machine's cores, unless --cpus says. With
//! --nested, it can run VMs of its own. --network is its network's policy, in a file, or on stdin for
//! `-`. Without one, `start --net-direct` allows every connection, and otherwise it has none.
//!
//! `exec` runs as --user, in --workdir, unless it says, and exits with its command's status (128 and
//! the signal for one a signal killed), or 255 if it couldn't be run. With -t it gets a terminal.
//! `shell` is a login shell, the user's own ($SHELL, as the agent sets it from /etc/passwd), in a
//! terminal. Both start a stopped machine that has its policy, but for an `exec` with --if-running,
//! which fails instead. `exec --socket SOCKET` runs through the agent at SOCKET, of no machine here.
//!
//! `configure` gives a stopped machine another policy, or other memory, or has it run VMs of its own
//! or not. `delete -f` kills one that runs, rather than stopping it. `info` is this machine's: its
//! memory and cores, what machines here can have, and its $BOTTLE_VM_HOME.
//!
//! `cp` copies as cp -r would (bottle-vm's copy). MACHINE:PATH is a path in that machine, `-` is a tar
//! on stdin (SRC) or stdout (DST), and any other is a path here. It says where it went.

use std::path::Path;
use std::process::ExitCode;
use std::{fs, io};

use bottle_agent_client::Start;
use bottle_formats::listing;
use bottle_formats::policy::Policy;
use bottle_vm::copy::{self, Side};
use bottle_vm::{Changes, Mount, New};

use crate::exec::{self, Asked};
use crate::{other, table};

const USAGE: &str = "vm create NAME --disk DISK:/ [--disk DISK:TARGET]... [OPTION]... [-- COMMAND [ARG]...] | start NAME [--net-direct] \
    | stop NAME | status NAME [--json] | exec NAME [--if-running] [-t] [-u USER] [-w DIR] [-e NAME=VALUE]... [--] COMMAND [ARG]... \
    | shell NAME | configure NAME [--network FILE|-] [--mem MIB] [--nested|--no-nested] | delete NAME [-f] | ls [--json] | info --json \
    | cp SRC DST (either MACHINE:PATH, - for a tar on stdin or stdout, or a path here)";

/// exec's first option, for a command that mustn't start its machine: one its user stopped, say.
const IF_RUNNING: &str = "--if-running";

/// What `shell` runs: a login shell, the user's own.
const LOGIN: [&str; 3] = ["/bin/sh", "-c", r#"exec "${SHELL:-/bin/sh}" -l"#];

/// Whether `vm ARGS` is no machine's here, so needs nothing of theirs moved (bottle_vm's relocate).
pub fn is_apart(args: &[String]) -> bool {
    matches!(args, [exec, socket, ..] if exec == "exec" && socket == "--socket")
}

/// `vm ARGS`: one of the commands above.
pub fn main(args: &[String]) -> io::Result<ExitCode> {
    let Some((command, args)) = args.split_first() else {
        return Err(usage("no command"));
    };
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match (command.as_str(), words.as_slice()) {
        ("ls", []) => print_list(&bottle_vm::all()),
        ("ls", ["--json"]) => println!("{}", serde_json::to_string(&bottle_vm::all())?),
        ("info", ["--json"]) => println!("{}", serde_json::to_string(&bottle_vm::info_of())?),
        ("cp", [src, dst]) => cp(src, dst)?,
        ("exec", ["--socket", socket, ..]) => {
            let asked = exec::asked(&args[2..]).map_err(|e| usage(&e))?;
            return exec::exec(asked, |start, controls| on_socket(socket, start, controls));
        }
        ("ls" | "info" | "cp", _) => return Err(usage(&format!("{command} doesn't take that"))),
        (
            "create" | "start" | "stop" | "status" | "exec" | "shell" | "configure" | "delete",
            [name, ..],
        ) if !name.starts_with('-') => return of_machine(command, name, &args[1..]),
        ("create" | "start" | "stop" | "status" | "exec" | "shell" | "configure" | "delete", _) => {
            return Err(usage(&format!("{command} needs a machine's name")));
        }
        _ => return Err(usage(&format!("no command {command}"))),
    }
    Ok(ExitCode::SUCCESS)
}

/// `COMMAND NAME ARGS`, for a command that takes a machine's name.
fn of_machine(command: &str, name: &str, args: &[String]) -> io::Result<ExitCode> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match (command, words.as_slice()) {
        ("create", _) => bottle_vm::make(name, new(args)?)?,
        ("start", []) => bottle_vm::start(name, false)?,
        ("start", ["--net-direct"]) => bottle_vm::start(name, true)?,
        ("stop", []) => bottle_vm::stop(name)?,
        ("status", []) => println!("{}", status(name)?.state),
        ("status", ["--json"]) => println!("{}", serde_json::to_string(&status(name)?)?),
        ("configure", _) => bottle_vm::configure(name, changes(args)?)?,
        ("delete", []) => bottle_vm::delete_now(name, false)?,
        ("delete", ["-f"]) => bottle_vm::delete_now(name, true)?,
        ("shell", []) => {
            let start = Start {
                argv: LOGIN.map(String::from).into(),
                ..Start::default()
            };
            return in_machine(name, true, Asked { start, tty: true });
        }
        ("exec", _) => {
            let if_running = words.first() == Some(&IF_RUNNING);
            let asked = exec::asked(&args[usize::from(if_running)..]).map_err(|e| usage(&e))?;
            return in_machine(name, !if_running, asked);
        }
        _ => return Err(usage(&format!("{command} doesn't take that"))),
    }
    Ok(ExitCode::SUCCESS)
}

fn usage(problem: &str) -> io::Error {
    other(format!("{problem}\nusage: bottle-runner {USAGE}"))
}

/// Runs `asked` in machine `name`, started first if `up`, as its user and in its workdir unless it says.
fn in_machine(name: &str, up: bool, mut asked: Asked) -> io::Result<ExitCode> {
    if up {
        bottle_vm::up(name)?;
    }
    let its = bottle_vm::as_its_user(name, Vec::new())?;
    // Before this terminal's made raw for it.
    if !bottle_vm::is_running(name) {
        return Err(other(format!("{name} isn't running")));
    }
    asked.start.user = asked.start.user.or(its.user);
    asked.start.cwd = asked.start.cwd.or(its.cwd);
    exec::exec(asked, |start, controls| {
        let (mut out, mut errors) = (io::stdout(), io::stderr());
        bottle_vm::run(name, start, io::stdin(), &mut out, &mut errors, controls)
    })
}

/// Runs `start` through the agent at `socket`.
fn on_socket(
    socket: &str,
    start: Start,
    controls: std::sync::mpsc::Receiver<bottle_agent_client::Control>,
) -> io::Result<i32> {
    let (mut out, mut errors) = (io::stdout(), io::stderr());
    let socket = Path::new(socket);
    bottle_agent_client::run(socket, start, io::stdin(), &mut out, &mut errors, controls)
        .map(bottle_agent_client::status)
        .map_err(|e| other(e.to_string()))
}

fn status(name: &str) -> io::Result<listing::Status> {
    let state = bottle_vm::state(name)?.ok_or_else(|| other(format!("no machine {name}")))?;
    Ok(listing::Status {
        name: name.into(),
        state,
    })
}

/// A network's policy as given: a file's, or stdin's for `-`. Refused unless it's one.
fn policy(arg: &str) -> io::Result<Policy> {
    let read = match arg {
        "-" => io::read_to_string(io::stdin()),
        path => fs::read_to_string(path),
    };
    let json = read.map_err(|e| other(format!("{arg}: {e}")))?;
    serde_json::from_str(&json).map_err(|e| other(format!("{arg}: {e}")))
}

/// What `create`'s options, `args`, say.
fn new(args: &[String]) -> io::Result<New> {
    let mut new = New::default();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let mut value = || {
            args.next()
                .cloned()
                .ok_or_else(|| other(format!("{arg} needs a value")))
        };
        let number = |v: String| {
            v.parse::<u64>()
                .map_err(|_| other(format!("{arg} {v}: not a number")))
        };
        let pair = |v: String| match v.split_once('=') {
            Some((k, v)) => Ok((k.to_string(), v.to_string())),
            None => Err(other(format!("{arg} {v}: not NAME=VALUE"))),
        };
        match arg.as_str() {
            "--disk" => {
                let given = value()?;
                match given.split_once(':') {
                    Some((name, target)) if !name.is_empty() && target.starts_with('/') => {
                        new.disks.push((name.into(), target.into()));
                    }
                    _ => return Err(other(format!("--disk {given}: not DISK:TARGET"))),
                }
            }
            "--cpus" => new.cpus = number(value()?)?,
            "--mem" => new.mem_mib = number(value()?)? as u32,
            "-e" => new.env.push(pair(value()?)?),
            "--user" => new.user = Some(value()?),
            "--workdir" => new.workdir = Some(value()?),
            "--network" => new.network = Some(policy(&value()?)?),
            "--nested" => new.nested = true,
            "--label" => new.labels.extend([pair(value()?)?]),
            // Read-only, unless it says :rw.
            "-v" => {
                let given = value()?;
                let (spec, writable) = match given.strip_suffix(":rw") {
                    Some(spec) => (spec, true),
                    None => (given.strip_suffix(":ro").unwrap_or(&given), false),
                };
                let (source, target) = spec
                    .rsplit_once(':')
                    .ok_or_else(|| other(format!("-v {given}: not SOURCE:TARGET[:ro|:rw]")))?;
                new.mounts.push(Mount {
                    source: source.into(),
                    target: target.into(),
                    writable,
                });
            }
            "--" => new.run = args.by_ref().cloned().collect(),
            other_arg => return Err(other(format!("unknown option {other_arg}"))),
        }
    }
    Ok(new)
}

/// What `configure`'s options, `args`, say.
fn changes(args: &[String]) -> io::Result<Changes> {
    if args.is_empty() {
        return Err(other(
            "configure takes --network FILE|-, --mem MIB, --nested, or --no-nested",
        ));
    }
    let mut changes = Changes::default();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let mut value = || {
            args.next()
                .ok_or_else(|| other(format!("{arg} needs a value")))
        };
        match arg.as_str() {
            "--network" => changes.network = Some(policy(value()?)?),
            "--mem" => {
                let mib = value()?;
                let parsed = mib.parse::<u32>().ok().filter(|mib| *mib > 0);
                changes.mem_mib =
                    Some(parsed.ok_or_else(|| other(format!("--mem {mib}: not MiB")))?);
            }
            "--nested" => changes.nested = Some(true),
            "--no-nested" => changes.nested = Some(false),
            _ => return Err(other(format!("unknown option {arg}"))),
        }
    }
    Ok(changes)
}

/// `cp SRC DST`: says where it went, but for a tar on stdout, which is all that's there.
fn cp(src: &str, dst: &str) -> io::Result<()> {
    let (src, dst) = (side(src), side(dst));
    let to = copy::copy(&src, &dst, io::stdin(), &mut io::stdout())?;
    if dst != Side::Stream {
        println!("{to}");
    }
    Ok(())
}

/// `-`, or MACHINE:PATH, if what's before the first colon is a machine there is, else a path here (so
/// ./a:b is one).
fn side(arg: &str) -> Side {
    if arg == "-" {
        return Side::Stream;
    }
    match arg.split_once(':') {
        Some((name, path)) if bottle_vm::is_machine(name) => Side::In(
            name.to_string(),
            if path.is_empty() { "." } else { path }.to_string(),
        ),
        _ => Side::Here(arg.into()),
    }
}

/// `machines`, as a table.
fn print_list(machines: &[listing::Machine]) {
    let mut table = vec![
        ["NAME", "STATE", "CPUS", "MEMORY", "LABELS"]
            .map(String::from)
            .to_vec(),
    ];
    for row in machines {
        let (cpus, memory, labels) = match &row.made {
            Some(made) => (
                made.cpus.to_string(),
                format!("{}M", made.mem_mib),
                made.labels
                    .iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect::<Vec<_>>()
                    .join(","),
            ),
            None => Default::default(),
        };
        table.push(vec![
            row.name.clone(),
            row.state.to_string(),
            cpus,
            memory,
            labels,
        ]);
    }
    table::print(&table);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_colon_names_a_machine_only_if_there_is_one() {
        assert_eq!(side("./a:b"), Side::Here("./a:b".into()));
        assert_eq!(side("nope:x"), Side::Here("nope:x".into()));
        assert_eq!(side("-"), Side::Stream);
        assert_eq!(side("./-"), Side::Here("./-".into()));
    }
}
