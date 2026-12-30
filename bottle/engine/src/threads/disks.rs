//! A thread's disks, and its sidecar's: disks of their own, on the runner their bottle is on (see
//! bottle-runner's disk.rs), that outlive it. The repo's spec gives every thread's bottle a disk at
//! a path (`bottle configure --disk /data:100G`), and a thread's settings give its own, or a
//! bigger one at the same path; a sidecar's are its own the same way, never the thread's.
//!
//! A disk is made, empty, as the first bottle of the thread given one at its path is, and kept
//! from then until the thread's deleted: a pause keeps it where it is, and so does a spec that no
//! longer gives it (the next bottle then hasn't it, and one given it again has it back). A bottle
//! made on another runner takes it there first, through this machine: what has data alone, the
//! old copy deleted once the new is whole. A bigger size grows it, as the next bottle's made; a
//! smaller one is refused. Renaming the thread keeps it, as it's named once, as it's made.
//!
//! A disk on a runner that's off can't be moved. A bottle made elsewhere meanwhile, the thread
//! taken over or resumed on another runner, gets a new one in its place, if the user agrees, and
//! the old one is left on its runner, to be deleted, unasked, when the runner's attached again
//! (runner::leave_disk). So is a deleted thread's. Nothing else deletes one.
//!
//! Where each is, is the thread's own: `disks.json` in its directory, beside its record, so
//! renaming the thread moves it too, and nothing that saves the record can lose one.

use std::fs;

use serde::{Deserialize, Serialize};

use crate::runners::{self, Runner};
use crate::specs::{self, Spec};
use crate::task::Task;
use crate::zones::Zone;

use super::{Thread, directory, lock};

const FILE: &str = "disks.json";

/// A disk of a thread's, or of its sidecar's: on `runner`, at `path` in its bottle.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Disk {
    pub path: String,
    /// Whether it's the sidecar's.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sidecar: bool,
    /// Its name on its runner: chosen as it's made, and kept.
    pub name: String,
    pub runner: String,
    /// How big it can grow, in G: "100G".
    pub size: String,
    /// The runner it was last being moved to, until it's there and that's saved. A copy there,
    /// if it has one, is whole (bottle-vm's receive puts it there only then). Its runner's has
    /// been used since only if a bottle was made there, which drops the copy (place).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moving: Option<String>,
}

impl Disk {
    /// What it is, as it's said: "disk /data", or "sidecar disk /data".
    pub fn said(&self) -> String {
        if self.sidecar {
            format!("sidecar disk {}", self.path)
        } else {
            format!("disk {}", self.path)
        }
    }
}

/// The thread's disks, and its sidecar's.
pub fn load(zone: &Zone, thread: &Thread) -> Result<Vec<Disk>, String> {
    let path = directory(zone, &thread.name).join(FILE);
    match crate::store::read_json(&path)? {
        Some(disks) => {
            serde_json::from_value(disks).map_err(|e| format!("{}: {e}", path.display()))
        }
        None => Ok(Vec::new()),
    }
}

/// Written whole, or not at all, with the thread's lock held.
fn save(held: &lock::Held, zone: &Zone, thread: &Thread, disks: &[Disk]) -> Result<(), String> {
    held.check(&thread.name)?;
    let path = directory(zone, &thread.name).join(FILE);
    if !disks.is_empty() {
        return crate::store::write_json(&path, &disks);
    }
    match fs::remove_file(&path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("{}: {e}", path.display()))
        }
        _ => Ok(()),
    }
}

/// The name a new disk at `path` is given: the bottle's, the path's, and a few random letters, so
/// one made again at a path, or after a rename, is another.
fn new_name(thread: &Thread, path: &str, sidecar: bool) -> String {
    let bottle = if sidecar {
        thread.sidecar_bottle()
    } else {
        thread.bottle.clone()
    };
    let at = path.trim_start_matches('/').replace('/', "-");
    let random = crate::uuid();
    format!("{bottle}-{at}-{}", &random[..6])
}

/// The thread's disks its next bottle would have, but can't, if it's to be made (the thread's
/// paused): each on another runner than the thread's, one that's off. It could have new ones in
/// their place (abandon).
pub fn stranded_on_resume(
    engine: &crate::engine::Engine,
    zone: &Zone,
    thread: &Thread,
) -> Result<Vec<Disk>, String> {
    if thread.broker || super::state_of(engine, zone, thread)? != crate::bottles::State::Paused {
        return Ok(Vec::new());
    }
    let spec = thread.settings.spec(zone, crate::zones::Which::Own)?;
    let to = super::runner_of(zone, thread)?;
    let to = to.as_deref().unwrap_or(runners::LOCAL);
    let mut found = load(zone, thread)?;
    found.retain(|disk| {
        !disk.sidecar
            && spec.disks.contains_key(&disk.path)
            && disk.runner != to
            && runners::get(engine.task(), &disk.runner).is_ok_and(|r| r.is_off())
    });
    Ok(found)
}

/// Leaves `gone`, disks of the thread's, on their runners, to be deleted when each is attached
/// again, and forgets them: the next bottle given one at its path gets a new one.
pub fn abandon(task: &Task, zone: &Zone, thread: &Thread, gone: &[Disk]) -> Result<(), String> {
    let (held, thread) = &lock::take(task, zone, thread, "given new disks")?;
    abandon_held(held, task, zone, thread, gone)
}

/// As abandon, with the thread's lock held.
pub(super) fn abandon_held(
    held: &lock::Held,
    task: &Task,
    zone: &Zone,
    thread: &Thread,
    gone: &[Disk],
) -> Result<(), String> {
    let mut disks = load(zone, thread)?;
    for disk in gone {
        drop_copy(task, thread, disk);
        leave(task, &disk.runner, &disk.name)?;
        disks.retain(|v| v.name != disk.name);
        save(held, zone, thread, &disks)?;
        crate::log::log!(
            "threads",
            "{}: its {} ({}) left on {}, to be deleted when it's attached again",
            thread.name,
            disk.said(),
            disk.name,
            disk.runner
        );
    }
    Ok(())
}

/// Undoes `abandon(zone, thread, gone)`: the thread's again, where they were, whatever new ones it
/// was given in their place deleted. Each step is tried, whatever fails.
pub(super) fn restore(
    held: &lock::Held,
    task: &Task,
    zone: &Zone,
    thread: &Thread,
    gone: &[Disk],
) -> Result<(), String> {
    let mut disks = load(zone, thread)?;
    for disk in gone {
        let _ = crate::runner::unleave_disk(&disk.runner, &disk.name);
        if let Some(at) = disks
            .iter()
            .position(|v| v.sidecar == disk.sidecar && v.path == disk.path)
        {
            let new = disks.remove(at);
            if let Ok(on) = runners::get(task, &new.runner) {
                let _ = on.remove_disk(&new.name);
            }
        }
        disks.push(disk.clone());
    }
    save(held, zone, thread, &disks)
}

/// The thread's disks (its sidecar's, if `sidecar`) that a bottle on runner `to` from `spec` is
/// to have, there: each made, if the thread has none at its path, moved there from another runner,
/// and grown to its size. Each by its name, at its path, as the bottle's made with them.
pub(super) fn place(
    held: &lock::Held,
    task: &Task,
    zone: &Zone,
    thread: &Thread,
    spec: &Spec,
    sidecar: bool,
    to: &str,
) -> Result<Vec<(String, String)>, String> {
    let mut disks = load(zone, thread)?;
    let mut placed = Vec::new();
    let there = runners::get(task, to)?;
    for (path, size) in spec.mounted() {
        let at = disks
            .iter()
            .position(|v| v.sidecar == sidecar && &v.path == path);
        let at = match at {
            Some(at) => at,
            None => {
                let disk = Disk {
                    path: path.clone(),
                    sidecar,
                    name: new_name(thread, path, sidecar),
                    runner: to.into(),
                    size: size.clone(),
                    moving: None,
                };
                task.step(&format!("Making its {}", disk.said()), || {
                    there.create_disk(&disk.name, specs::gib(size))
                })?;
                disks.push(disk);
                save(held, zone, thread, &disks)?;
                disks.len() - 1
            }
        };
        if disks[at].runner != to {
            move_to(held, task, zone, thread, &mut disks, at, &there)?;
        } else if disks[at].moving.is_some() {
            // A move that didn't finish, and this copy is used again: the other one's out of date.
            drop_copy(task, thread, &disks[at]);
            disks[at].moving = None;
            save(held, zone, thread, &disks)?;
        }
        let disk = &mut disks[at];
        let (has, wanted) = (specs::gib(&disk.size), specs::gib(size));
        // Shrinking would take resize2fs and e2fsck on the runner (see bottle-disk's store.rs).
        if wanted < has {
            return Err(format!(
                "thread {}'s {} is {}, and a disk only grows: give it {} or more",
                thread.name,
                disk.said(),
                disk.size,
                disk.size
            ));
        }
        if wanted > has {
            there.grow_disk(&disk.name, wanted)?;
            disk.size = size.clone();
            save(held, zone, thread, &disks)?;
        }
        placed.push((disks[at].name.clone(), path.clone()));
    }
    Ok(placed)
}

/// Moves the thread's disk `disks[at]` to `to`: copied there whole, then deleted where it was,
/// which, should that fail, is left to be deleted when that runner's attached again. One a move
/// before got to `to` with (its `moving`), but didn't say so, is taken as it is there.
fn move_to(
    held: &lock::Held,
    task: &Task,
    zone: &Zone,
    thread: &Thread,
    disks: &mut [Disk],
    at: usize,
    to: &Runner,
) -> Result<(), String> {
    let disk = disks[at].clone();
    let from = runners::get(task, &disk.runner)?;
    let there = disk.moving.as_deref() == Some(&to.name) && to.disks()?.contains_key(&disk.name);
    if !there {
        if disk.moving.is_some() {
            drop_copy(task, thread, &disk);
        }
        if from.is_off() {
            return Err(format!(
                "thread {}'s {} is on runner {}, which is off: turn it on, or take the thread over \
                 with a new one (`bottle claude {}` on a terminal offers to)",
                thread.name,
                disk.said(),
                disk.runner,
                thread.name
            ));
        }
        // Said first: should what follows the copy not be saved, the next move knows what's there.
        disks[at].moving = Some(to.name.clone());
        save(held, zone, thread, disks)?;
        let moving = format!(
            "Moving its {} from {} to {}",
            disk.said(),
            disk.runner,
            to.name
        );
        task.step(&moving, || from.copy_disk(&disk.name, to))?;
    }
    disks[at].runner = to.name.clone();
    disks[at].moving = None;
    save(held, zone, thread, disks)?;
    crate::log::log!(
        "threads",
        "{}: its {} moved from {} to {}",
        thread.name,
        disk.said(),
        disk.runner,
        to.name
    );
    if let Err(e) = from.remove_disk(&disk.name) {
        crate::task::say!(
            task,
            "threads",
            "bottle: thread {}'s {} is still on {} too ({e}): it's deleted there when that's attached again",
            thread.name,
            disk.said(),
            disk.runner
        );
        leave(task, &disk.runner, &disk.name)?;
    }
    Ok(())
}

/// Leaves disk `name` on `runner`, to be deleted when it's attached again. This machine is never
/// detached, so one here that couldn't be deleted stays, and is said to.
fn leave(task: &Task, runner: &str, name: &str) -> Result<(), String> {
    if runner == runners::LOCAL {
        crate::task::say!(
            task,
            "threads",
            "bottle: disk {name} is left here: `bottle disk rm {name}` deletes it"
        );
        return Ok(());
    }
    crate::runner::leave_disk(runner, name).map_err(|e| e.to_string())
}

/// Deletes disk `name` on `on`, if it's there: whether it could be asked to, which it can't while
/// `on` is off.
fn remove(on: &Runner, name: &str) -> Result<bool, String> {
    if on.is_off() {
        return Ok(false);
    }
    match on.remove_disk(name) {
        Err(e) if !crate::builds::is_gone(&e) => Err(e),
        _ => Ok(true),
    }
}

/// Deletes the copy of `disk` a move that didn't finish may have left on the runner it was
/// moving to, if there's one, or leaves it there to be deleted when that runner's attached again.
fn drop_copy(task: &Task, thread: &Thread, disk: &Disk) {
    let Some(runner) = disk.moving.as_deref() else {
        return;
    };
    if let Ok(on) = runners::get(task, runner)
        && !matches!(remove(&on, &disk.name), Ok(true))
    {
        let _ = leave(task, runner, &disk.name);
    }
    crate::log::log!(
        "threads",
        "{}: what a move of its {} left on {runner}, dropped",
        thread.name,
        disk.said()
    );
}

/// Deletes the thread's disks, and its sidecar's: each on a runner that's off is left there, to be
/// deleted when it's attached again, and that's said.
pub(super) fn delete_all(
    held: &lock::Held,
    task: &Task,
    zone: &Zone,
    thread: &Thread,
) -> Result<(), String> {
    let mut disks = load(zone, thread)?;
    while let Some(disk) = disks.first().cloned() {
        drop_copy(task, thread, &disk);
        // A runner removed takes what's on it out of bottle's reach.
        if let Ok(on) = runners::get(task, &disk.runner)
            && !remove(&on, &disk.name)?
        {
            leave(task, &disk.runner, &disk.name)?;
            crate::task::say!(
                task,
                "threads",
                "bottle: thread {}'s {} is on runner {}, which is off: it's deleted when the runner's \
                     attached again (`bottle runner attach {}`)",
                thread.name,
                disk.said(),
                disk.runner,
                disk.runner
            );
        }
        disks.remove(0);
        save(held, zone, thread, &disks)?;
    }
    Ok(())
}

/// Each runner's disks, as used_on lists them: what each takes up and how big it can grow, by name;
/// None for a runner that couldn't say.
pub(super) type Listed =
    std::collections::BTreeMap<String, Option<std::collections::BTreeMap<String, (u64, u64)>>>;

/// A disk a thread has on a runner, as a listing counts it: one of its own, or its bottle's root.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Held {
    pub runner: String,
    /// Its name there.
    pub name: String,
    /// How big it can grow, in GiB, as its spec says: what's counted when its runner can't say.
    pub size_gib: u64,
}

/// Every disk the thread has on runners, its own (`sidecar`: its sidecar's) and `bottle`'s root,
/// whether its spec gives them now or not: what deleting it would give back.
pub(super) fn held(
    disks: &[Disk],
    sidecar: bool,
    bottle: Option<&crate::bottles::Bottle>,
) -> Vec<Held> {
    let root = bottle.map(|b| Held {
        runner: b.runner.clone(),
        name: b.machine().to_string(),
        size_gib: b.spec.root_gib(),
    });
    root.into_iter()
        .chain(disks.iter().filter(|d| d.sidecar == sidecar).map(|d| Held {
            runner: d.runner.clone(),
            name: d.name.clone(),
            size_gib: specs::gib(&d.size),
        }))
        .collect()
}

/// Each disk on `runners` as bottle-runner there lists it, by runner, then disk: how much of it is
/// used (what it takes up there, not what its filesystem says), and how big it can grow. A runner
/// that's off, or doesn't answer soon, has None. Each asked once, all at once.
pub(super) fn used_on(task: &Task, runners: &std::collections::BTreeSet<String>) -> Listed {
    let detached = crate::runner::detached().unwrap_or_default();
    std::thread::scope(|scope| {
        let asked: Vec<_> = runners
            .iter()
            .map(|name| {
                let off = detached.get(name).copied().unwrap_or(false);
                scope.spawn(move || {
                    let used = match off {
                        true => None,
                        false => runners::get(task, name)
                            .and_then(|r| r.disks())
                            .ok()
                            .map(|all| {
                                all.into_iter()
                                    .map(|(n, d)| (n, (d.used, d.size_gib)))
                                    .collect()
                            }),
                    };
                    (name.clone(), used)
                })
            })
            .collect();
        asked.into_iter().map(|h| h.join().unwrap()).collect()
    })
}

/// How much of some disks is used, of how big they can grow, all together.
#[derive(Debug, Clone, PartialEq)]
pub struct Usage {
    /// In bytes; None if it can't be told.
    pub used: Option<u64>,
    pub size_gib: u64,
}

/// How much of `held` is used, their runners having listed `listed`; None if there are none.
pub(super) fn usage(held: &[Held], listed: &Listed) -> Option<Usage> {
    if held.is_empty() {
        return None;
    }
    let mut all = Usage {
        used: Some(0),
        size_gib: 0,
    };
    for disk in held {
        let there = listed
            .get(&disk.runner)
            .and_then(Option::as_ref)
            .and_then(|disks| disks.get(&disk.name).copied());
        all.used = all.used.zip(there).map(|(sum, (used, _))| sum + used);
        all.size_gib += there.map_or(disk.size_gib, |(_, gib)| gib);
    }
    Some(all)
}

/// What deleting the thread would lose of its disks: a line for each, with how much of it is
/// used, where that can be asked.
pub fn losses(task: &Task, zone: &Zone, thread: &Thread) -> Result<Vec<String>, String> {
    let disks = load(zone, thread)?;
    let on: std::collections::BTreeSet<String> = disks.iter().map(|d| d.runner.clone()).collect();
    let listed = used_on(task, &on);
    let mut lines = Vec::new();
    for disk in disks {
        let used = (listed.get(&disk.runner).and_then(Option::as_ref))
            .and_then(|all| all.get(&disk.name).map(|&(used, _)| used));
        let used = match used {
            Some(bytes) => format!("{} of it used", crate::units::human_size(bytes)),
            None => "how much of it is used can't be asked".into(),
        };
        lines.push(format!(
            "its {}: everything on it ({}, {used}, on runner {})",
            disk.said(),
            disk.size,
            disk.runner
        ));
    }
    Ok(lines)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn usage_sums_what_is_used_of_how_big_they_can_grow() {
        let held = |name: &str, runner: &str, gib: u64| Held {
            runner: runner.into(),
            name: name.into(),
            size_gib: gib,
        };
        let (a, b) = (held("a", "box", 100), held("b", "local", 20));
        let used = BTreeMap::from([
            (
                "box".to_string(),
                Some(BTreeMap::from([("a".to_string(), (20u64 << 30, 100))])),
            ),
            (
                // Grown since the spec said 20G: what's there is what's counted.
                "local".to_string(),
                Some(BTreeMap::from([("b".to_string(), (1u64 << 30, 30))])),
            ),
            ("off".to_string(), None),
        ]);
        let of = |used: Option<u64>, size_gib| {
            Some(Usage {
                used: used.map(|gib| gib << 30),
                size_gib,
            })
        };
        assert_eq!(usage(&[a.clone(), b.clone()], &used), of(Some(21), 130));
        assert_eq!(usage(std::slice::from_ref(&b), &used), of(Some(1), 30));
        assert_eq!(usage(&[], &used), None);
        let c = held("c", "off", 5);
        assert_eq!(usage(&[b, c], &used), of(None, 35));
    }
}
