//! Archiving: putting a thread away that you think you're done with, without losing it.
//!
//! Only a thread without a bottle (paused or missing) is archived, and nothing of it is deleted:
//! its record and snapshot stay in its slot, marked archived, its notes where they are, and its
//! lane's namespaces in your repo. What goes is its remote, `bottle/<thread>`, so a fetch of every
//! remote leaves it alone, and with it the upstream of your branches that tracked it, which the
//! record keeps. The same goes for its lane in each other repo it works in that's there. From then, nothing reaches it by name (record.rs's `all`, `load` and `exists`
//! leave it out), and a new thread can't take its name. Its proposals to the shared notes stay
//! proposed, as a deleted thread's do. Unarchiving gives back the remote and the upstreams.

use std::path::Path;

use crate::bottles::State;
use crate::engine::Engine;
use crate::git::{git, succeeds};
use crate::lanes::Lane;
use crate::task::Task;
use crate::zones::Zone;

use super::checkouts::lanes;
use super::lifecycle::now;
use super::record::{Archived, Thread};
use super::state::state_of;
use super::{lock, recorded, save};

/// Archive the thread, which must have no bottle.
pub fn archive(engine: &Engine, zone: &Zone, thread: &Thread) -> Result<Thread, String> {
    let (held, thread) = &lock::take(engine.task(), zone, thread, "archived")?;
    put_away(held, engine, zone, thread)
}

/// Whether a thread in `state` is archived only once it's paused.
pub fn pauses_first(state: State) -> bool {
    !matches!(state, State::Paused | State::Missing)
}

/// Pause the thread, its agent asked to get ready, then archive it.
pub fn pause_and_archive(engine: &Engine, zone: &Zone, thread: &Thread) -> Result<Thread, String> {
    super::pause(engine, zone, thread, true)?;
    // As it is now it's paused.
    archive(engine, zone, &super::load(zone, &thread.name)?)
}

/// As archive, but None if something else is being done to the thread, rather than wait for it.
pub fn archive_now(
    engine: &Engine,
    zone: &Zone,
    thread: &Thread,
) -> Result<Option<Thread>, String> {
    let Some((held, thread)) = &lock::try_take(zone, thread, "archived")? else {
        return Ok(None);
    };
    put_away(held, engine, zone, thread).map(Some)
}

/// What archive does, the thread's lock held.
fn put_away(
    held: &lock::Held,
    engine: &Engine,
    zone: &Zone,
    thread: &Thread,
) -> Result<Thread, String> {
    let name = &thread.name;
    if thread.broker {
        return Err("the broker can't be archived".into());
    }
    engine.forget(std::slice::from_ref(&thread.bottle));
    let state = state_of(engine, zone, thread)?;
    if pauses_first(state) {
        return Err(format!(
            "thread {name} is {state}: only a paused thread is archived (`bottle pause {name}` first)"
        ));
    }
    // Its own repo's lane is the first, if its zone is a repo.
    let lanes = lanes(zone, thread);
    let mut tracked = lanes
        .iter()
        .map(|(path, lane)| Ok((path.clone(), tracking(path, lane)?)))
        .collect::<Result<Vec<_>, String>>()?;
    let own = match zone.repo() {
        Some(_) => tracked.remove(0).1,
        None => Vec::new(),
    };
    tracked.retain(|(_, tracking)| !tracking.is_empty());
    let archived = Thread {
        archived: Some(Archived {
            when: now(),
            tracking: own,
            elsewhere: tracked,
        }),
        ..thread.clone()
    };
    // Recorded first: if forgetting the remote fails, it's archived with the remote still there,
    // and unarchiving puts that right.
    save(held, zone, &archived, Vec::new())?;
    for (path, lane) in &lanes {
        let remote = lane.remote();
        if succeeds(
            &["config", "--get", &format!("remote.{remote}.url")],
            Some(path),
        ) {
            git(&["remote", "remove", remote], Some(path))?;
        }
    }
    crate::log::log!("threads", "{name}: archived");
    Ok(archived)
}

/// Unarchive the thread of the name: its remote back, and the upstreams of your branches that
/// tracked it, those still there.
pub fn unarchive(task: &Task, zone: &Zone, name: &str) -> Result<Thread, String> {
    let none = || {
        format!(
            "no archived thread named {} in {}",
            crate::quoted(name),
            zone.path.display()
        )
    };
    let thread = recorded(zone, name)
        .filter(|t| t.archived.is_some())
        .ok_or_else(none)?;
    let (held, thread) = lock::take(task, zone, &thread, "unarchived")?;
    let archived = thread.archived.clone().ok_or_else(none)?;
    for (n, (path, lane)) in lanes(zone, &thread).into_iter().enumerate() {
        let tracked = match n {
            0 if zone.repo().is_some() => Some(&archived.tracking),
            _ => archived
                .elsewhere
                .iter()
                .find(|(repo, _)| *repo == path)
                .map(|(_, tracking)| tracking),
        };
        give_back(&path, &lane, tracked.map_or(&[], Vec::as_slice))?;
    }
    let back = Thread {
        archived: None,
        ..thread
    };
    save(&held, zone, &back, Vec::new())?;
    crate::log::log!("threads", "{name}: unarchived");
    Ok(back)
}

/// Your remote for `lane` in the repo at `path` again, and the upstreams of your branches there that
/// tracked it, those still there.
fn give_back(path: &Path, lane: &Lane, tracking: &[(String, String)]) -> Result<(), String> {
    lane.register(path)?;
    // Its branches fetched again, as the remote had them, for the upstreams to be of.
    let _ = git(&["fetch", "-q", lane.remote()], Some(path));
    for (branch, merge) in tracking {
        let there = format!("refs/heads/{branch}");
        if !succeeds(&["rev-parse", "-q", "--verify", &there], Some(path)) {
            continue;
        }
        let set = |key: &str, value: &str| {
            let key = format!("branch.{branch}.{key}");
            git(&["config", &key, value], Some(path))
        };
        set("remote", lane.remote())?;
        set("merge", merge)?;
    }
    Ok(())
}

/// Your branches in the repo at `path` whose upstream is your remote for `lane`, and the branch of it
/// each tracks.
fn tracking(path: &Path, lane: &Lane) -> Result<Vec<(String, String)>, String> {
    let config = git(
        &["config", "--get-regexp", r"^branch\..*\.remote$"],
        Some(path),
    )
    .unwrap_or_default();
    let mut found = Vec::new();
    for line in config.lines() {
        let Some((key, value)) = line.split_once(' ') else {
            continue;
        };
        if value != lane.remote() {
            continue;
        }
        let branch = &key["branch.".len()..key.len() - ".remote".len()];
        if let Ok(merge) = git(
            &["config", "--get", &format!("branch.{branch}.merge")],
            Some(path),
        ) && !merge.is_empty()
        {
            found.push((branch.to_string(), merge));
        }
    }
    Ok(found)
}
