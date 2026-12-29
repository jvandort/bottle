//! bottle-vm's machines: bottles' VMs, kept: made once, started and stopped any number of times,
//! their disks kept between. By name, each command's first argument:
//!
//!     bottle-vm create NAME --disk DISK:/ [--disk DISK:TARGET]... [--cpus N] [--mem MIB]
//!                       [-v SOURCE:TARGET[:ro|:rw]]...
//!                       [-e NAME=VALUE]... [--user USER]
//!                       [--workdir DIR] [--label NAME=VALUE]...
//!                       [--network FILE|-] [--nested] [-- COMMAND [ARG]...]
//!     bottle-vm start NAME [--net-direct]
//!     bottle-vm stop NAME
//!     bottle-vm status NAME [--json]
//!     bottle-vm exec NAME [--if-running] [-t] [-u USER] [-w DIR] [-e NAME=VALUE]... [--] COMMAND [ARG]...
//!     bottle-vm shell NAME
//!     bottle-vm configure NAME [--network FILE|-] [--mem MIB] [--nested|--no-nested]
//!     bottle-vm delete NAME [-f]
//!     bottle-vm ls [--json]
//!     bottle-vm info --json
//!
//! Each --disk DISK:TARGET is a disk of the store (see disks.rs), read-write at TARGET, one
//! machine's at a time. The one at / is its root, where everything it changes goes, over the chain
//! of disks it's on (its parent, and theirs), read-only under it, stacked by overlayfs. Only the
//! root can be on others, and none with children can be mounted: what's on it would change. A
//! machine makes and deletes no disk: its disks are there before it, and after. COMMAND, if there's one, is started at each
//! start, with what -e gives, as everything in the machine has. Mounts are read-only, unless one
//! says :rw. A machine is a directory, $BOTTLE_VM_HOME/krun/machines/NAME: its config, and, while it
//! runs, its pid, its agent's socket and its console's log. Started, it runs
//! in the background, as `bottle-vm boot` ($BOTTLE_BOOT instead, a program taking boot's
//! arguments, to try this without VMs); start returns once its agent answers. Its network is the
//! policy it was made with (--network: kept as its network.json, see bottle-net's policy),
//! every connection decided by it, cached and routed hosts' TLS answered with its own caching CA,
//! made for that policy's hosts as it starts. Without one, with --net-direct, every connection's
//! allowed; otherwise, it has none. A machine is "created" until it's first started, then "running"
//! or "stopped". Its hostname is its name. It has all of this
//! machine's cores, unless --cpus says. With --nested, it can run VMs of its own. --user and --workdir are who and where `exec` runs a command unless it says;
//! labels are its creator's, shown by `ls`. `shell` is a login shell, the user's own ($SHELL, as
//! the agent sets it from /etc/passwd), in a terminal. `shell` and `exec` start a stopped machine
//! that has its policy, but for an `exec` with --if-running, which fails instead. `configure` gives a stopped machine another policy, or other memory, or has it run VMs of its own or not. `info` is this
//! machine's: its memory and cores, what machines here can have, and its $BOTTLE_VM_HOME.

use commands::{configure, delete, exec, start, status};
use lifecycle::Machine;
use ls::ls;

use std::io::{self};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::FAILED;

mod commands;
mod lifecycle;
mod ls;

pub use commands::{
    Mount, New, as_its_user, delete_now, info, info_of, is_running, logs_of, make, mounted_disks,
    run, start_now, unpack_from,
};
pub use ls::{all, print_table};

pub const USAGE: &str = "create NAME --disk DISK:/ [--disk DISK:TARGET]... [OPTION]... [-- COMMAND [ARG]...] | start NAME [--net-direct] \
    | stop NAME | status NAME [--json] | exec NAME [--if-running] [-t] [-u USER] [-w DIR] [-e NAME=VALUE]... [--] COMMAND [ARG]... \
    | shell NAME | configure NAME [--network FILE|-] [--mem MIB] [--nested|--no-nested] | delete NAME [-f] | ls [--json] | info --json | cp SRC DST (either NAME:PATH)";

/// How long a stopped machine's VM gets to end, before it's killed.
const STOP_TIMEOUT: Duration = Duration::from_secs(20);

/// What a machine is made with.
#[derive(Debug, Serialize, Deserialize)]
struct Config {
    /// Its disks, by where they're mounted: its root at /.
    disks: std::collections::BTreeMap<String, String>,
    cpus: u8,
    mem_mib: u32,
    env: Vec<(String, String)>,
    /// Host directories, read-only in it at their targets...
    mounts: Vec<(PathBuf, String)>,
    /// ...but for these targets', writable (-v SOURCE:TARGET:rw).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    writable: Vec<String>,
    /// What's run at each start.
    #[serde(default)]
    run: Option<Vec<String>>,
    /// Who `exec` runs a command as, and where, unless it says.
    #[serde(default)]
    user: Option<String>,
    #[serde(default)]
    workdir: Option<String>,
    /// What its creator says of it, shown by `ls`.
    #[serde(default)]
    labels: std::collections::BTreeMap<String, String>,
    /// Its hostname, if it isn't its name; empty for none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hostname: Option<String>,
    /// Whether it can run VMs of its own.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    nested: bool,
}

/// A machine command (see the module's doc): `ls`, or one whose first argument is a machine's name.
pub fn main(command: &str, args: Vec<String>) -> ExitCode {
    if command == "ls" {
        return done(ls(&args));
    }
    let Some((name, rest)) = args.split_first().filter(|(n, _)| !n.starts_with('-')) else {
        return crate::usage_error(&format!("{command} needs a machine's name"));
    };
    let machine = match Machine::new(name) {
        Ok(machine) => machine,
        Err(e) => return crate::usage_error(&e.to_string()),
    };
    done(match command {
        "create" => New::given(rest).and_then(|new| make(name, new)),
        "start" => start(&machine, rest),
        "stop" if rest.is_empty() => machine.stop(),
        "status" => status(&machine, rest),
        "configure" => configure(&machine, rest),
        "delete" => delete(&machine, rest),
        "shell" if !rest.is_empty() => {
            return crate::usage_error("shell takes a machine's name alone");
        }
        "shell" => match machine.up() {
            Ok(()) => return exec(&machine, LOGIN.map(String::from).to_vec()),
            failed => failed,
        },
        // Only if it's running already: exec refuses one that isn't.
        "exec" if rest.first().is_some_and(|a| a == IF_RUNNING) => {
            return exec(&machine, rest[1..].to_vec());
        }
        "exec" => match machine.up() {
            Ok(()) => return exec(&machine, rest.to_vec()),
            failed => failed,
        },
        _ => return crate::usage_error(USAGE),
    })
}

/// exec's first option, for a command that mustn't start its machine: one its user stopped, say.
const IF_RUNNING: &str = "--if-running";

/// What `shell` runs: a login shell, the user's own, in a terminal.
const LOGIN: [&str; 5] = [
    "-t",
    "--",
    "/bin/sh",
    "-c",
    r#"exec "${SHELL:-/bin/sh}" -l"#,
];

fn done(result: io::Result<()>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("bottle-vm: {e}");
            ExitCode::from(FAILED)
        }
    }
}

pub fn other(message: impl Into<String>) -> io::Error {
    io::Error::other(message.into())
}

/// Where machines are: $BOTTLE_VM_HOME/krun/machines.
fn machines() -> PathBuf {
    crate::home().join("krun/machines")
}

/// Whether `name` is a machine there is.
pub fn is_machine(name: &str) -> bool {
    Machine::new(name).is_ok_and(|m| m.exists())
}

/// Whether `name` can be a machine's name, or a disk's.
pub fn is_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

#[cfg(test)]
mod tests {
    use super::lifecycle::Machine;
    use super::*;

    #[test]
    fn names_are_plain() {
        assert!(Machine::new("bottle-abc_1.2").is_ok());
        for bad in ["", ".hidden", "a/b", "a b", "../x"] {
            assert!(Machine::new(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_long_directory_gets_a_short_socket() {
        let short = Machine {
            name: "m".into(),
            dir: "/h/.bottle/krun/machines/m".into(),
        };
        assert_eq!(
            short.socket(),
            PathBuf::from("/h/.bottle/krun/machines/m/agent.sock")
        );
        let long = Machine {
            name: "m".into(),
            dir: PathBuf::from("/h").join("x".repeat(120)),
        };
        let socket = long.socket();
        assert!(socket.starts_with("/tmp/"), "{}", socket.display());
        assert!(socket.as_os_str().len() < 100);
    }
}
