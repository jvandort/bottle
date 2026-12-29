//! Machines: bottles' VMs, kept, by name. Each is made once, and started and stopped any number of
//! times, its disks kept between.
//!
//! A machine's disks are of bottle-disk's store, each read-write at its target, and one machine's at
//! a time. The one at / is its root, where everything it changes goes, over the chain of disks it's
//! on (its parent, and theirs), read-only under it, stacked by overlayfs. Only the root can be on
//! others, and none with children can be mounted, as what's on it would change. A machine makes and
//! deletes no disk: its disks are there before it, and after.
//!
//! A machine is a directory, $BOTTLE_VM_HOME/krun/machines/NAME, with its config, and, while it runs,
//! its pid, its agent's socket, and its console's log. Started, it runs in the background, as this
//! program run again with `boot` ($BOTTLE_BOOT instead, a program taking boot's arguments, to try
//! this without VMs), and starting it returns once its agent answers.
//!
//! Its network is the policy it was made with (kept as its network.json, see bottle-net's policy).
//! Every connection is decided by it, and cached and routed hosts' TLS is answered with its own
//! caching CA, made for that policy's hosts as it starts. Without a policy, every connection is
//! allowed if it's started direct, and otherwise it has none.
//!
//! A machine is "created" until it's first started, then "running" or "stopped". What it was made to
//! run is started at each start, with its environment, as everything in it has. Its user and workdir
//! are who and where a command runs unless it says, and its labels are its creator's.

use lifecycle::Machine;

use std::io;
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

mod commands;
mod lifecycle;
mod ls;

pub use commands::{
    Changes, Mount, New, as_its_user, configure, delete_now, info_of, is_running, logs_of, make,
    mounted_disks, run, start, state, stop, unpack_from, up,
};
pub use ls::all;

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
