//! The other machines bottle makes bottles on, over ssh. `bottle runner`'s commands are
//! cli/runner.rs's, on what's here and in threads/detach.rs.
//!
//! A runner is a Linux machine with /dev/kvm, reached as the user's own ssh reaches it: a
//! DESTINATION from ~/.ssh/config, or user@host, with their keys and agent. ssh runs in batch mode,
//! never asking for a password or a host key: a runner it can't reach without asking is unreachable.
//! Each runner gets one shared connection (ssh's ControlMaster), kept for a while after its last
//! use. A runner has bottle-runner and nothing else of bottle's, in ~/.bottle/dist there: the
//! distribution for its architecture of the bottle-runner bottle runs here, copied over whenever it
//! differs, file by file (ensure_dist), before anything's asked of it. That's bottle-runner's own, if
//! it's built for the runner's target, else the one beside it (`dist-TARGET`; in
//! $BOTTLE_RUNNER_DISTS instead, if it's set): every distribution is built with bottle-runner, so none
//! is built for a runner when it's used.
//!
//! bottle asks bottle-runner there for what it does with a runner's machines as it asks this
//! machine's, as a command it runs (`command`): ssh there, over the shared connection, the runner's
//! distribution made current first. `bottle vm --runner NAME ARGS...` is bottle-runner's ARGS there,
//! its own machines by their own names (cli/replaced.rs): its output, exit status and (for `exec -t`
//! and `shell`) terminal this process's. Paths in its arguments are the runner's. What it reads of
//! this machine's comes on its stdin. `runner ssh` is the shared connection, for a
//! command there: what git's GIT_SSH_COMMAND can be, with a URL `NAME:PATH` and
//! GIT_SSH_VARIANT=simple. `runner check` says what a machine (a runner's, or one to add) is and
//! what it lacks, and adds nothing.
//!
//! bottle serve keeps each unix socket of its services reachable on a runner its bottles are on
//! (forward::forward_until, in a thread of its own), over the shared connection, which it holds
//! open while it does: connected again whenever ssh drops, waiting longer each time, up to a
//! minute.
//!
//! `runner detach` is for turning a runner off: it pauses the threads running there, so their
//! snapshots are here and they can resume anywhere, and stops its other running machines (asking
//! first, on a terminal; told no, or with no one to ask, it touches nothing and stays attached), and
//! marks it detached; `--offline` marks one that's off already, unasked. A detached runner isn't asked
//! anything. Using one again (anything bottle asks of it, `runner ssh`) attaches it again if it answers, and says it's
//! off if it doesn't; `runner attach` does that alone, and names the machines detaching it stopped.
//! Machines left there as bottle's no longer (`leave`: a thread's bottle, its thread taken over while
//! the runner was off) are threads' to delete, as the user agrees, as `runner attach` attaches it
//! (threads::left_on);
//! while any is, using it doesn't attach it, but says to. So with disks left there (`leave_disk`:
//! a deleted thread's, or one a thread was given a new one in place of, while the runner was off),
//! which attaching it deletes, unasked: whoever left them agreed to that.
//! `runner rm` forgets one, touching nothing there. `runner home` says its user's home there, which
//! paths there (a forward's sockets, say) are under: asked once, and kept with it.
//!
//! Runners are listed in bottle's home, runners.json, `{"version": 1, "runners": {NAME: {"ssh":
//! DESTINATION, "home": PATH, "detached": {"at": SECONDS, "stopped": [MACHINE]...}, "left": {MACHINE:
//! {...}}, "left_disks": [DISK]...}}}`, what's said of a machine left its leaver's; what else an
//! entry says is kept as it is.

use ssh::Runner;

use crate::lock::Lock;
use crate::task::Task;

use std::collections::BTreeMap;
use std::fs;
use std::io::{self};
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// What bottle-runner's own messages start with.
pub const SAYS: &str = "bottle-runner: ";

mod dist;
mod forward;
mod manage;
mod ssh;
mod there;

pub use forward::forward_until;
pub use manage::{
    add, attach, check, detach, is_detached, list, remove, running, ssh_command, stop,
};
pub use there::{command, reached};

/// ssh's own failures, connecting or authenticating, exit 255.
const SSH_FAILED: i32 = 255;
/// How long a runner's shared connection outlives its last use, in seconds.
const PERSIST: u32 = 600;
/// How long to wait for a runner to answer at all, in seconds: one that's off is said to be, soon.
const CONNECT_TIMEOUT: u32 = 10;
/// macOS caps unix socket paths at 104 bytes; a control socket's is ssh's to extend, by up to 17.
const MAX_CONTROL_PATH: usize = 80;
/// Where a runner has bottle-runner, under its home.
const DIST: &str = ".bottle/dist";
/// Beside a distribution's files, as bottle's build writes it: each one's sha256 and name, as
/// sha256sum writes them.
const MANIFEST: &str = ".files";
/// The longest a forward waits to connect again.
const MOST_BACKOFF: Duration = Duration::from_secs(60);

#[derive(Debug, Default, Serialize, Deserialize)]
struct Registry {
    version: u32,
    runners: BTreeMap<String, Entry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    ssh: String,
    /// What else is said of it (that it's detached, say).
    #[serde(flatten)]
    rest: serde_json::Map<String, serde_json::Value>,
}

impl Entry {
    fn detached(&self) -> bool {
        self.rest.contains_key("detached")
    }
}

fn registry_path() -> PathBuf {
    crate::home().join("runners.json")
}

fn registry() -> io::Result<Registry> {
    let path = registry_path();
    let json = match fs::read(&path) {
        Ok(json) => json,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(Registry {
                version: 1,
                ..Default::default()
            });
        }
        Err(e) => return Err(e),
    };
    serde_json::from_slice(&json).map_err(|e| other(format!("{}: {e}", path.display())))
}

/// The registry, as `f` changes it, written back, with no other process's change in between: the
/// only way it's written.
fn update<T>(f: impl FnOnce(&mut Registry) -> io::Result<T>) -> io::Result<T> {
    let path = registry_path();
    fs::create_dir_all(path.parent().unwrap())?;
    let _held = Lock::at(path.with_extension("lock"))
        .wait("changing the runners")
        .map_err(other)?;
    let mut registry = registry()?;
    let done = f(&mut registry)?;
    crate::store::write_bytes(&path, &serde_json::to_vec_pretty(&registry).unwrap())
        .map_err(other)?;
    Ok(done)
}

/// Every runner added, by name.
fn registered() -> io::Result<BTreeMap<String, Entry>> {
    Ok(registry()?.runners)
}

/// Marks runner `name` detached, having stopped `detached` (Some), or attached (None).
fn mark(name: &str, detached: Option<&[String]>) -> io::Result<()> {
    update(|registry| {
        let entry = registry
            .runners
            .get_mut(name)
            .ok_or_else(|| other(format!("no runner named {name}")))?;
        match detached {
            Some(stopped) => {
                entry.rest.insert(
                    "detached".into(),
                    serde_json::json!({"at": now(), "stopped": stopped}),
                );
            }
            None => {
                entry.rest.remove("detached");
            }
        }
        Ok(())
    })
}

/// Machines left on runner `name` (`leave`), each a JSON object of what's said of it, by machine.
pub fn left(name: &str) -> io::Result<BTreeMap<String, serde_json::Value>> {
    left_in(name, "left")
}

/// Machine `machine`, on runner `name`, left there as bottle's no longer, `about` it saying what of: for
/// whoever attaches the runner again to delete. One that's not detached is detached, unasked, as
/// `runner detach --offline` does: that's what's answered by attaching it.
pub fn leave(name: &str, machine: &str, about: serde_json::Value) -> io::Result<()> {
    leave_in(name, "left", machine, about)
}

/// Machine `machine`, left on runner `name`, no longer: deleted, or bottle's again.
pub fn unleave(name: &str, machine: &str) -> io::Result<()> {
    unleave_in(name, "left", machine)
}

/// Disks left on runner `name` to be deleted (`leave_disk`), by name.
pub fn left_disks(name: &str) -> io::Result<Vec<String>> {
    Ok(left_in(name, "left_disks")?.into_keys().collect())
}

/// Disk `disk`, on runner `name`, left there for whoever attaches the runner again to delete:
/// its thread's deleted, or has a new one, and it was off. Detached, as `leave` does.
pub fn leave_disk(name: &str, disk: &str) -> io::Result<()> {
    leave_in(name, "left_disks", disk, serde_json::json!({}))
}

/// Disk `disk`, left on runner `name`, no longer: deleted.
pub fn unleave_disk(name: &str, disk: &str) -> io::Result<()> {
    unleave_in(name, "left_disks", disk)
}

fn left_in(name: &str, key: &str) -> io::Result<BTreeMap<String, serde_json::Value>> {
    Ok(registered()?
        .remove(name)
        .and_then(|e| e.rest.get(key).and_then(|l| l.as_object()).cloned())
        .map(|l| l.into_iter().collect())
        .unwrap_or_default())
}

fn leave_in(name: &str, key: &str, item: &str, about: serde_json::Value) -> io::Result<()> {
    update(|registry| {
        let entry = registry
            .runners
            .get_mut(name)
            .ok_or_else(|| other(format!("no runner named {name}")))?;
        if !entry.detached() {
            entry.rest.insert(
                "detached".into(),
                serde_json::json!({"at": now(), "stopped": []}),
            );
        }
        let left = entry
            .rest
            .entry(key)
            .or_insert_with(|| serde_json::json!({}));
        if let Some(left) = left.as_object_mut() {
            left.insert(item.into(), about);
        }
        Ok(())
    })
}

fn unleave_in(name: &str, key: &str, item: &str) -> io::Result<()> {
    update(|registry| {
        if let Some(entry) = registry.runners.get_mut(name)
            && let Some(left) = entry.rest.get_mut(key).and_then(|l| l.as_object_mut())
        {
            left.remove(item);
            if left.is_empty() {
                entry.rest.remove(key);
            }
        }
        Ok(())
    })
}

/// Now, in seconds, as an entry says when.
fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Every runner added, by name: whether it's detached.
pub fn detached() -> io::Result<BTreeMap<String, bool>> {
    Ok(registered()?
        .into_iter()
        .map(|(name, entry)| {
            let detached = entry.detached();
            (name, detached)
        })
        .collect())
}

fn other(message: impl Into<String>) -> io::Error {
    io::Error::other(message.into())
}

/// Runner `name`'s user's home there, asked once and kept in its entry.
pub fn home(task: &Task, name: &str) -> io::Result<String> {
    let entry = registered()?
        .remove(name)
        .ok_or_else(|| other(format!("no runner named {name}")))?;
    if let Some(home) = entry.rest.get("home").and_then(|h| h.as_str()) {
        return Ok(home.to_string());
    }
    let runner = Runner::named(task, name)?;
    let output = runner.run(r#"printf %s "$HOME""#, None)?;
    let home = String::from_utf8_lossy(&output.stdout).into_owned();
    if !output.status.success() || !home.starts_with('/') {
        return Err(other(format!(
            "runner {name}: no home ({})",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    update(|registry| {
        if let Some(entry) = registry.runners.get_mut(name) {
            entry.rest.insert("home".into(), home.clone().into());
        }
        Ok(())
    })?;
    Ok(home)
}
