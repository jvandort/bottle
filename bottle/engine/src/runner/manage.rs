//! Runners added, listed, and forgotten, what one has and lacks, and one detached to be turned off, and
//! attached again. What's asked of the user on the way, and said, is cli/runner.rs's.

use std::io;
use std::process::{Command, Stdio};

use crate::task::Task;

use super::ssh::Runner;
use super::{Entry, Registry, mark, other, registered, registry, update};

/// Checks a machine, copies bottle-runner there, and adds it as runner `name`.
pub fn add(task: &Task, name: &str, destination: &str) -> io::Result<()> {
    if name.is_empty()
        || name == "local"
        || name.starts_with('-')
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
    {
        return Err(other(format!(
            "invalid runner name {name:?}: use letters, digits, '.', '_' or '-', and not local"
        )));
    }
    let taken = |registry: &Registry| match registry.runners.get(name) {
        Some(known) if known.ssh != destination => Err(other(format!(
            "runner {name} is already {}; `bottle runner rm {name}` first",
            known.ssh
        ))),
        _ => Ok(()),
    };
    taken(&registry()?)?;
    let runner = Runner::new(task, name, destination);
    let missing = runner.missing()?;
    if !missing.is_empty() {
        return Err(other(format!(
            "{destination} can't be a runner yet; it needs: {}",
            missing.join("; ")
        )));
    }
    runner.ensure_dist()?;
    // Asked again: it may have been added meanwhile.
    update(|registry| {
        taken(registry)?;
        registry
            .runners
            .entry(name.to_string())
            .or_insert_with(|| Entry {
                ssh: destination.to_string(),
                rest: Default::default(),
            });
        Ok(())
    })
}

/// A runner added.
pub struct Listed {
    pub name: String,
    /// Where ssh reaches it.
    pub ssh: String,
    /// Since when it's been detached, in seconds, if it is.
    pub detached: Option<f64>,
}

/// Every runner added, by name.
pub fn list() -> io::Result<Vec<Listed>> {
    let listed = registered()?.into_iter().map(|(name, entry)| Listed {
        name,
        detached: entry
            .rest
            .get("detached")
            .map(|d| d["at"].as_f64().unwrap_or_default()),
        ssh: entry.ssh,
    });
    Ok(listed.collect())
}

/// Forgets runner `name`. Nothing there is touched, so what's bottle's there is to be deleted first.
pub fn remove(name: &str) -> io::Result<()> {
    update(|registry| match registry.runners.remove(name) {
        Some(_) => Ok(()),
        None => Err(other(format!("no runner named {name}"))),
    })
}

/// What a machine is, and what it lacks to be a runner.
pub struct Checked {
    pub os: String,
    pub arch: String,
    pub kvm: bool,
    pub git: bool,
    pub missing: Vec<String>,
}

/// What runner `target` (a name), or the machine at DESTINATION `target`, is and lacks.
pub fn check(task: &Task, target: &str) -> io::Result<Checked> {
    let runner = Runner::named(task, target).unwrap_or_else(|_| Runner::new(task, target, target));
    let found = runner.found()?;
    let get = |k: &str| found.get(k).cloned().unwrap_or_default();
    Ok(Checked {
        os: get("os"),
        arch: get("arch"),
        kvm: get("kvm") == "yes",
        git: get("git") == "yes",
        missing: runner.missing()?,
    })
}

/// ssh to runner `name`, on its shared connection, running `command` there, if there's any, with
/// ssh's own choice of whether it has a terminal.
pub fn ssh_command(task: &Task, name: &str, command: &[String]) -> io::Result<Command> {
    let mut ssh = Runner::named(task, name)?.ssh(None);
    ssh.args(command);
    Ok(ssh)
}

/// Runner `name` as it was added, its being detached left as it is.
fn added(task: &Task, name: &str) -> io::Result<Runner> {
    let entry = registered()?.remove(name);
    let entry: Entry = entry.ok_or_else(|| other(format!("no runner named {name}")))?;
    Ok(Runner::new(task, name, entry.ssh))
}

/// Whether runner `name` is detached.
pub fn is_detached(name: &str) -> io::Result<bool> {
    let entry = registered()?.remove(name);
    Ok(entry
        .ok_or_else(|| other(format!("no runner named {name}")))?
        .detached())
}

/// The machines running on runner `name`, by their names there.
pub fn running(task: &Task, name: &str) -> io::Result<Vec<String>> {
    let runner = added(task, name)?;
    runner.ensure_dist()?;
    let output = runner
        .cli(&["vm".into(), "ls".into(), "--json".into()], Some(false))
        .stdin(Stdio::null())
        .output()?;
    runner.reached(&output)?;
    if !output.status.success() {
        return Err(other(String::from_utf8_lossy(&output.stderr).trim()));
    }
    let listed: Vec<bottle_formats::listing::Machine> =
        serde_json::from_slice(&output.stdout).map_err(io::Error::other)?;
    Ok(listed
        .into_iter()
        .filter(|m| m.state == bottle_formats::listing::State::Running)
        .map(|m| m.name)
        .collect())
}

/// Stops machine `machine` on runner `name`.
pub fn stop(task: &Task, name: &str, machine: &str) -> io::Result<()> {
    let runner = added(task, name)?;
    let out = runner
        .cli(&["vm".into(), "stop".into(), machine.into()], Some(false))
        .stdin(Stdio::null())
        .output()?;
    runner.reached(&out)?;
    if !out.status.success() {
        return Err(other(format!("couldn't stop {machine} on {name}")));
    }
    Ok(())
}

/// Marks runner `name` detached, its machines `stopped` for that. It isn't asked anything.
pub fn detach(name: &str, stopped: &[String]) -> io::Result<()> {
    mark(name, Some(stopped))
}

/// Attaches runner `name` again, once it answers: the machines stopped when it was detached.
pub fn attach(task: &Task, name: &str) -> io::Result<Vec<String>> {
    let entry = registered()?
        .remove(name)
        .ok_or_else(|| other(format!("no runner named {name}")))?;
    let stopped = entry
        .rest
        .get("detached")
        .and_then(|d| d["stopped"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|m| m.as_str().map(String::from))
        .collect();
    Runner::new(task, name, entry.ssh).found()?;
    mark(name, None)?;
    Ok(stopped)
}
