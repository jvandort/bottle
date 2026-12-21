//! Archiving: putting a thread away that you think you're done with, without losing it.
//!
//! Only a thread without a bottle (paused or missing) is archived, and nothing of it is deleted:
//! its record and snapshot stay in its slot, marked archived, its notes where they are, and its
//! lane's namespaces in your repo. What goes is its remote, `bottle/<thread>`, so a fetch of every
//! remote leaves it alone, and with it the upstream of your branches that tracked it, which the
//! record keeps. From then, nothing reaches it by name (record.rs's `all`, `load` and `exists`
//! leave it out), and a new thread can't take its name. Its proposals to the shared notes stay
//! proposed, as a deleted thread's do. Unarchiving gives back the remote and the upstreams.

use crate::bottles::State;
use crate::engine::Engine;
use crate::git::{git, succeeds};
use crate::lanes::Lane;
use crate::repos::Repo;

use super::lifecycle::now;
use super::record::{Archived, Thread};
use super::state::state_of;
use super::{recorded, save};

/// Archive the thread, which must have no bottle.
pub fn archive(engine: &Engine, repo: &Repo, thread: &Thread) -> Result<Thread, String> {
    let name = &thread.name;
    if thread.broker {
        return Err("the broker can't be archived".into());
    }
    let state = state_of(engine, repo, thread)?;
    if !matches!(state, State::Paused | State::Missing) {
        return Err(format!(
            "thread {name} is {state}: only a paused thread is archived (`bottle pause {name}` first)"
        ));
    }
    let tracking = tracking(repo, name)?;
    let archived = Thread {
        archived: Some(Archived {
            when: now(),
            tracking,
        }),
        ..thread.clone()
    };
    // Recorded first: if forgetting the remote fails, it's archived with the remote still there,
    // and unarchiving puts that right.
    save(repo, &archived, Vec::new())?;
    let remote = Lane::of(name).remote().to_string();
    if succeeds(
        &["config", "--get", &format!("remote.{remote}.url")],
        Some(&repo.path),
    ) {
        git(&["remote", "remove", &remote], Some(&repo.path))?;
    }
    crate::log::log!("threads", "{name}: archived");
    Ok(archived)
}

/// Unarchive the thread of the name: its remote back, and the upstreams of your branches that
/// tracked it, those still there.
pub fn unarchive(repo: &Repo, name: &str) -> Result<Thread, String> {
    let Some(thread) = recorded(repo, name).filter(|t| t.archived.is_some()) else {
        return Err(format!(
            "no archived thread named {} in {}",
            crate::quoted(name),
            repo.path.display()
        ));
    };
    let archived = thread.archived.clone().unwrap();
    Lane::of(name).register(&repo.path)?;
    let remote = Lane::of(name).remote().to_string();
    // Its branches fetched again, as the remote had them, for the upstreams to be of.
    let _ = git(&["fetch", "-q", &remote], Some(&repo.path));
    for (branch, merge) in &archived.tracking {
        if !succeeds(
            &[
                "rev-parse",
                "-q",
                "--verify",
                &format!("refs/heads/{branch}"),
            ],
            Some(&repo.path),
        ) {
            continue;
        }
        git(
            &["config", &format!("branch.{branch}.remote"), &remote],
            Some(&repo.path),
        )?;
        git(
            &["config", &format!("branch.{branch}.merge"), merge],
            Some(&repo.path),
        )?;
    }
    let back = Thread {
        archived: None,
        ..thread
    };
    save(repo, &back, Vec::new())?;
    crate::log::log!("threads", "{name}: unarchived");
    Ok(back)
}

/// Your branches whose upstream is the thread's remote, and the branch of it each tracks.
fn tracking(repo: &Repo, name: &str) -> Result<Vec<(String, String)>, String> {
    let remote = Lane::of(name).remote().to_string();
    let config = git(
        &["config", "--get-regexp", r"^branch\..*\.remote$"],
        Some(&repo.path),
    )
    .unwrap_or_default();
    let mut found = Vec::new();
    for line in config.lines() {
        let Some((key, value)) = line.split_once(' ') else {
            continue;
        };
        if value != remote {
            continue;
        }
        let branch = &key["branch.".len()..key.len() - ".remote".len()];
        if let Ok(merge) = git(
            &["config", "--get", &format!("branch.{branch}.merge")],
            Some(&repo.path),
        ) && !merge.is_empty()
        {
            found.push((branch.to_string(), merge));
        }
    }
    Ok(found)
}
