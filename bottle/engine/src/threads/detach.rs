//! Detaching a runner, so it can be turned off, and attaching it again: what's done to the threads
//! and machines on it, and in what order.
//!
//! Detaching pauses the threads running there and stops its other machines, and it's marked detached
//! only once nothing runs. Attaching deletes what was left there while it was off, machines
//! only as whoever's asking agrees (Clearing), and it stays detached if any of that fails.

use crate::task::Task;
use crate::{builds, runner, runners};

use super::pause::pause_on;
use super::takeover::{Left, delete_left_disk, left_disks_on, left_on};

/// A runner to be detached, and what that would stop.
pub struct Detaching {
    runner: String,
    /// The machines running there, threads' bottles among them. Detaching it is for whoever
    /// agrees to these being paused and stopped.
    pub running: Vec<String>,
}

/// What detaching a runner just did.
pub enum Did<'a> {
    Paused(&'a str),
    Stopped(&'a str),
}

/// What detaching runner `name` would stop; None if it's detached already.
pub fn detaching(task: &Task, name: &str) -> Result<Option<Detaching>, String> {
    if runner::is_detached(name).map_err(|e| e.to_string())? {
        return Ok(None);
    }
    Ok(Some(Detaching {
        runner: name.into(),
        running: running(task, name)?,
    }))
}

fn running(task: &Task, name: &str) -> Result<Vec<String>, String> {
    runner::running(task, name)
        .map_err(|e| format!("{e}; if it's off already, `bottle runner detach {name} --offline`"))
}

impl Detaching {
    /// Detaches it, once nothing runs there: the threads there paused, each one's agent asked to get
    /// ready first, and its other machines stopped, `did` told of each. Any that fails leaves it
    /// attached.
    pub fn detach(self, task: &Task, did: &mut dyn FnMut(Did)) -> Result<(), String> {
        let name = &self.runner;
        let mut stopped = Vec::new();
        if !self.running.is_empty() {
            // A thread not paused (Ctrl-C, say) leaves the runner attached, and the rest running.
            let paused = pause_on(task, name)
                .map_err(|e| format!("{e}; runner {name} is still attached"))?;
            for thread in &paused {
                did(Did::Paused(thread));
            }
            for machine in running(task, name)? {
                runner::stop(task, name, &machine).map_err(|e| e.to_string())?;
                did(Did::Stopped(&machine));
                stopped.push(machine);
            }
            let still = running(task, name)?;
            if !still.is_empty() {
                return Err(format!(
                    "runner {name} still runs {}: `bottle runner detach {name}` again",
                    still.join(", ")
                ));
            }
        }
        runner::detach(name, &stopped).map_err(|e| e.to_string())?;
        // Its bottles are no longer answered, nor forwarded to.
        crate::daemon::Serve::new(task).sync(None)
    }
}

/// Whoever attaches a runner: asked about each machine left there, and told what became of it.
pub trait Clearing {
    /// Whether to delete `left`, which has `lost` that its thread's lane doesn't. One kept is asked
    /// about again as the runner's next attached.
    fn agreed(&mut self, left: &Left, lost: &[String]) -> bool;
    /// `left` was kept, unasked: its thread has nothing newer.
    fn kept_as_latest(&mut self, left: &Left);
    fn deleted(&mut self, left: &Left);
    fn deleted_disk(&mut self, disk: &str);
}

/// Attaches runner `name` again, once it answers, and deletes what was left there: the machines
/// that were running when it was detached.
pub fn attach_runner(
    task: &Task,
    name: &str,
    clearing: &mut dyn Clearing,
) -> Result<Vec<String>, String> {
    let stopped = runner::attach(task, name).map_err(|e| e.to_string())?;
    // Before anything else is asked of it: a machine kept stays fenced off (bottle serve answers it
    // nothing). What couldn't be deleted leaves the runner detached, and it's tried again.
    if let Err(e) = clear_left(task, name, clearing) {
        runner::detach(name, &stopped).map_err(|e| e.to_string())?;
        return Err(e);
    }
    Ok(stopped)
}

/// Deletes the machines left on runner `name` when their threads were taken over, those `clearing`
/// agrees to. Then the disks left there, and what nothing wants there.
fn clear_left(task: &Task, name: &str, clearing: &mut dyn Clearing) -> Result<(), String> {
    let mut failed = Vec::new();
    for left in left_on(task, name)? {
        let Some(lost) = left.loses(task)? else {
            clearing.kept_as_latest(&left);
            continue;
        };
        if !clearing.agreed(&left, &lost) {
            continue;
        }
        match left.delete(task) {
            Ok(()) => clearing.deleted(&left),
            Err(e) => failed.push(format!("{}: {e}", left.machine)),
        }
    }
    for disk in left_disks_on(task, name)? {
        match delete_left_disk(task, name, &disk) {
            Ok(()) => clearing.deleted_disk(&disk),
            Err(e) => failed.push(format!("disk {disk}: {e}")),
        }
    }
    // Sidecars left by threads paused while it was off, and the images nothing wants.
    builds::sweep(&runners::get(task, name)?);
    if failed.is_empty() {
        return Ok(());
    }
    Err(format!(
        "couldn't delete what's left on {name} ({}): `bottle runner attach {name}` tries again",
        failed.join("; ")
    ))
}
