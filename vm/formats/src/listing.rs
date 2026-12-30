//! What bottle-runner says of its machines, its disks, and the machine it's on, with `--json`: `ls`,
//! `status`, `disk ls`, `info`.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Where a machine is: made and never started, running, or stopped since.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Created,
    Running,
    Stopped,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::Created => "created",
            State::Running => "running",
            State::Stopped => "stopped",
        }
    }
}

impl fmt::Display for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// `bottle-runner vm status NAME --json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    pub name: String,
    pub state: State,
}

/// A row of `bottle-runner vm ls --json`: a machine, and how it was made (None for one whose config
/// can't be read).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Machine {
    pub name: String,
    pub state: State,
    #[serde(flatten, default, skip_serializing_if = "Option::is_none")]
    pub made: Option<Made>,
}

/// How a machine was made: its resources, its disks by where they're mounted (its root at /), and
/// its labels.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Made {
    pub cpus: u8,
    pub mem_mib: u32,
    #[serde(default)]
    pub disks: BTreeMap<String, String>,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
}

/// A row of `bottle-runner disk ls --json`: a disk, the one it's on (its parent), its maker's labels,
/// when it was made (milliseconds since 1970), how big it can grow (its size), how much of that it
/// takes up on this machine's disk (used, in bytes: a sparse file's blocks), and the machine that has
/// it mounted, and where, if one does.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Disk {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub labels: BTreeMap<String, String>,
    #[serde(default)]
    pub created: u64,
    pub size_gib: u64,
    pub used: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
}

/// `bottle-runner vm info --json`: the machine it runs on, as its VMs can have it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Info {
    pub memory_mib: u64,
    pub cpus: u64,
    /// Its architecture, and its VMs', as Rust names it: `aarch64`, `x86_64`.
    pub arch: String,
    /// Its home, $BOTTLE_VM_HOME.
    pub home: PathBuf,
    /// How many mounts and disks a machine here has room for, the disks its own is on and its own
    /// among them.
    pub room: usize,
}

/// A size as a person reads it in a column: whole units, but for a few of one, "1.5G".
pub fn short_size(bytes: u64) -> String {
    for (unit, scale) in [
        ("T", 1u64 << 40),
        ("G", 1 << 30),
        ("M", 1 << 20),
        ("K", 1 << 10),
    ] {
        if bytes >= scale {
            let n = bytes as f64 / scale as f64;
            return match n < 10.0 && unit != "K" {
                true => format!("{:.1}{unit}", n).replace(".0", ""),
                false => format!("{}{unit}", n.round()),
            };
        }
    }
    format!("{bytes}B")
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_short_size_is_whole_units_but_for_a_few() {
        assert_eq!(super::short_size(1536 << 20), "1.5G");
        assert_eq!(super::short_size(2253 << 20), "2.2G");
        assert_eq!(super::short_size(300 << 20), "300M");
        assert_eq!(super::short_size(54 << 30), "54G");
        assert_eq!(super::short_size(4096), "4K");
        assert_eq!(super::short_size(0), "0B");
    }

    use super::*;

    #[test]
    fn a_machine_whose_config_cant_be_read_is_listed_by_name_and_state() {
        let row: Machine = serde_json::from_str(r#"{"name": "m", "state": "stopped"}"#).unwrap();
        assert_eq!((row.state, &row.made), (State::Stopped, &None));
        assert_eq!(
            serde_json::to_string(&row).unwrap(),
            r#"{"name":"m","state":"stopped"}"#
        );
        let made: Machine = serde_json::from_str(
            r#"{"name": "m", "state": "running", "cpus": 2, "mem_mib": 4096,
                "disks": {"/": "m"}, "labels": {"bottle": "1"}}"#,
        )
        .unwrap();
        assert_eq!(made.made.unwrap().labels["bottle"], "1");
    }
}
