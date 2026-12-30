//! Taking a thread over: resuming it from its latest snapshot, here (or on another runner), while
//! its bottle is on a runner that's off, so a thread whose runner was turned off without a pause
//! goes on from where its snapshot has it. Whatever the bottle did since is thrown away: the user
//! agrees to that first (`bottle claude` asks, when the runner is off).
//!
//! The bottle is left on its runner, bottle's no longer (bottles::abandon): nothing starts it or
//! answers it, and bottle serve answers a machine only by the runner it's bound on, so one of the
//! same name there reaches nothing of the thread's. The runner keeps a note of it (runner::leave,
//! which detaches it, so its coming back is an attach), and attaching it again asks to delete it,
//! once the thread has something newer than it: a bottle, or a snapshot taken since (left_on).
//!
//! Its disks on that runner are left there too, and the new bottle gets new ones, empty: those
//! left are deleted, unasked, as the runner's attached again (the user agreed to that, taking it
//! over). Its sidecar's are its sidecar's runner's, and stay.

use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::json;

use crate::bottles::{State, USER};
use crate::engine::Engine;
use crate::task::Task;
use crate::zones::{self, Zone};
use crate::{runner, runners};

use super::checkouts::working;
use super::pause::{resume, unpushed, unpushed_in_snapshot, work_script};
use super::state::states;
use super::{Settings, Thread, directory, load, save, snapshot_taken};

/// What taking a thread over throws away, for the user to read before agreeing.
pub struct Takeover {
    /// The runner its bottle's on, and how that is (detached, or unreachable).
    pub runner: String,
    pub state: State,
    /// When its snapshot was taken.
    pub taken: f64,
    /// What the snapshot has that the lane doesn't.
    pub unpushed: Vec<String>,
    /// Its disks there, which it gets new ones in place of.
    pub disks: Vec<super::disks::Disk>,
}

/// What taking the thread over onto runner `to` would be; None if it can't be: its bottle isn't on
/// a runner that's off (or it's on `to`), or it has no snapshot to go on from.
pub fn takeover_plan(
    engine: &Engine,
    zone: &Zone,
    thread: &Thread,
    to: &str,
) -> Result<Option<Takeover>, String> {
    if thread.broker {
        return Ok(None);
    }
    let row = states(engine, zone, std::slice::from_ref(thread))?
        .remove(&thread.name)
        .unwrap();
    let state = row.status.state;
    let Some(place) = row.status.bottle.as_ref().map(|b| b.runner.clone()) else {
        return Ok(None);
    };
    if !state.runner_off() || place == to {
        return Ok(None);
    }
    let Some(taken) = snapshot_taken(zone, thread) else {
        return Ok(None);
    };
    let disks = super::disks::load(zone, thread)?
        .into_iter()
        .filter(|v| !v.sidecar && v.runner == place)
        .collect();
    Ok(Some(Takeover {
        runner: place,
        state,
        taken,
        unpushed: unpushed_in_snapshot(zone, thread, &[])?,
        disks,
    }))
}

/// Take the thread over onto runner `to`, as `plan` says, from its snapshot: its bottle left where
/// it is, its runner `to` from now on, and a new bottle made there with its snapshot restored. On
/// any failure, it's as it was: its bottle its own again, on its runner. `force` is resume's.
pub fn takeover(
    engine: &Engine,
    zone: &Zone,
    thread: &Thread,
    plan: &Takeover,
    to: &str,
    force: bool,
) -> Result<Thread, String> {
    let (held, thread) = &super::lock::take(engine.task(), zone, thread, "taken over")?;
    let old = engine.abandon(&thread.bottle)?;
    let about = json!({
        "repo": zone.path,
        "thread": thread.name,
        "workdir": old.workdir(),
        "at": now(),
    });
    let moved = Thread {
        settings: Settings {
            runner: Some(to.into()),
            ..thread.settings.clone()
        },
        ..thread.clone()
    };
    let done = runner::leave(&plan.runner, old.machine(), about)
        .map_err(|e| e.to_string())
        .and_then(|()| super::disks::abandon_held(held, engine.task(), zone, thread, &plan.disks))
        .and_then(|()| save(held, zone, &moved, Vec::new()))
        .and_then(|()| resume(held, engine, zone, &moved, force));
    if let Err(e) = done {
        let engine = engine.undoing();
        let _ = save(held, zone, thread, Vec::new());
        let _ = super::disks::restore(held, engine.task(), zone, thread, &plan.disks);
        let _ = engine.readopt(&old, &directory(zone, &thread.name));
        let _ = runner::unleave(&plan.runner, old.machine());
        return Err(e);
    }
    crate::log::log!(
        "threads",
        "{}: taken over from {}, onto {to}",
        thread.name,
        plan.runner
    );
    Ok(moved)
}

/// A machine left on a runner when its thread was taken over.
pub struct Left {
    runner: String,
    pub machine: String,
    /// The thread taken over, and its repo's path, as they were then.
    pub thread: String,
    repo: String,
    /// When it was, in seconds.
    pub at: f64,
    /// Where in it the thread's repo is.
    workdir: Option<String>,
}

/// The machines left on runner `name` when their threads were taken over, those that are still
/// there: one that's gone is forgotten.
pub fn left_on(task: &Task, name: &str) -> Result<Vec<Left>, String> {
    let on = runners::get(task, name)?;
    let mut left = Vec::new();
    for (machine, about) in runner::left(name).map_err(|e| e.to_string())? {
        if on.state(&machine)?.is_none() {
            runner::unleave(name, &machine).map_err(|e| e.to_string())?;
            continue;
        }
        let said = |key: &str| about[key].as_str().map(String::from);
        left.push(Left {
            runner: name.into(),
            machine,
            thread: said("thread").unwrap_or_default(),
            repo: said("repo").unwrap_or_default(),
            at: about["at"].as_f64().unwrap_or_default(),
            workdir: said("workdir"),
        });
    }
    Ok(left)
}

impl Left {
    /// What the machine has that its thread's lane doesn't, for the user to read before agreeing to
    /// delete it: it's started, to be asked. None if its thread has nothing newer (no bottle, nor a
    /// snapshot taken since): it's the thread's latest, and to be kept. One whose thread isn't found
    /// (its repo moved, or it was deleted) has what can't be told.
    pub fn loses(&self, task: &Task) -> Result<Option<Vec<String>>, String> {
        let on = runners::get(task, &self.runner)?;
        let place = format!("{}, left on {}", self.machine, self.runner);
        let found = zones::known()
            .into_iter()
            .find(|r| r.path.to_str() == Some(&self.repo))
            .and_then(|r| load(&r, &self.thread).ok().map(|t| (r, t)));
        let Some((zone, thread)) = &found else {
            return Ok(Some(vec![format!(
                "what it has can't be told: there's no thread {} in a repo at {} (moved, or deleted)",
                self.thread, self.repo
            )]));
        };
        let engine = Engine::new(task.clone());
        let bottle = engine.status(std::slice::from_ref(&thread.bottle))?[&thread.bottle].state;
        if bottle == State::Missing && !snapshot_taken(zone, thread).is_some_and(|t| t > self.at) {
            return Ok(None);
        }
        // The thread still has every repo it had then, as its record keeps them. One it's
        // had since isn't in the machine, which then says nothing of it.
        let mut all = working(zone, thread);
        if let (Some(own), Some(workdir)) = (all.first_mut(), &self.workdir) {
            own.path = workdir.into();
        }
        let asked = on.start(&self.machine).and_then(|()| {
            all.into_iter()
                .map(|one| {
                    let script = ["sh".into(), "-c".into(), work_script(&one.path)];
                    let work = on.exec(&self.machine, &script, Some(USER), None)?;
                    Ok((one, work))
                })
                .collect::<Result<Vec<_>, _>>()
        });
        let found = match asked {
            Ok(found) => found,
            Err(e) => {
                return Ok(Some(vec![format!(
                    "whatever is in it, which couldn't be asked ({e})"
                )]));
            }
        };
        let mut lost = Vec::new();
        for (one, work) in found {
            lost.extend(unpushed(&one, &work, &place)?);
        }
        Ok(Some(lost))
    }

    /// Deletes it.
    pub fn delete(&self, task: &Task) -> Result<(), String> {
        runners::get(task, &self.runner)?.delete(&self.machine)?;
        runner::unleave(&self.runner, &self.machine).map_err(|e| e.to_string())
    }
}

/// The disks left on runner `name`, each by a thread deleted or given a new one in its place, to be
/// deleted unasked, as that was agreed to (delete_left_disk). One a machine there still has isn't
/// among them, but stays with it, for the next attach. One that's gone is forgotten.
pub fn left_disks_on(task: &Task, name: &str) -> Result<Vec<String>, String> {
    let left = runner::left_disks(name).map_err(|e| e.to_string())?;
    if left.is_empty() {
        return Ok(left);
    }
    let there = runners::get(task, name)?.disks()?;
    let mut disks = Vec::new();
    for disk in left {
        match there.get(&disk) {
            Some(found) if found.machine.is_some() => {}
            Some(_) => disks.push(disk),
            None => runner::unleave_disk(name, &disk).map_err(|e| e.to_string())?,
        }
    }
    Ok(disks)
}

/// Deletes disk `disk`, left on runner `name`.
pub fn delete_left_disk(task: &Task, name: &str, disk: &str) -> Result<(), String> {
    runners::get(task, name)?.remove_disk(disk)?;
    runner::unleave_disk(name, disk).map_err(|e| e.to_string())
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}
