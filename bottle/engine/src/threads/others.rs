//! The other repos a repo's threads work in (`bottle configure --git`). The repo's settings say which
//! ones a bottle made from now on has, and a thread can be given more of its own. What a thread has is
//! in its own record, added as a bottle is made for it: one taken out of the settings is still one that
//! the threads with it have.

use std::path::{Path, PathBuf};

use crate::advice::advice;
use crate::engine::Engine;
use crate::git::succeeds;
use crate::lanes::Lane;
use crate::notes;
use crate::repos::{self, Repo};
use crate::store;
use crate::task::Task;
use crate::zones::{self, OtherRepo, Zone};

use super::checkouts::{lanes, mounts, register_lanes};
use super::record::{WorkRepo, directory, every, is_name};
use super::sidecar::{has_it, sidecar_state, sidecar_told};
use super::{Thread, WORKSPACE, lock, save};

/// Where a thread has the repo called `name` from now on, with `taken` the paths it has already:
/// `<root>/<name>`. A root that's a checkout itself, as WORKSPACE is for a thread from before, can't
/// have another in it, nor can two of a name be in one. Then it's the next: `/workspace2`, and so on.
pub(super) fn place(root: &str, name: &str, taken: &[&str]) -> String {
    let mut n = 1;
    loop {
        let dir = match n {
            1 => root.to_string(),
            _ => format!("{root}{n}"),
        };
        let path = format!("{dir}/{name}");
        if !taken.contains(&dir.as_str()) && !taken.contains(&path.as_str()) {
            return path;
        }
        n += 1;
    }
}

/// Other repos `all` of `repo`'s, with those at `add` added and those named `remove` taken away,
/// checked but not saved.
///
/// One of the name of one that's gone is that one, moved.
pub fn others_changed(
    zone: &Zone,
    mut all: Vec<OtherRepo>,
    add: &[String],
    remove: &[String],
) -> Result<Vec<OtherRepo>, String> {
    for name in remove {
        let Some(at) = all.iter().position(|r| r.name == *name) else {
            let there: Vec<&str> = all.iter().map(|r| r.name.as_str()).collect();
            return Err(format!(
                "{} has no other repo {name} to take away (it has: {})",
                zone.name,
                if there.is_empty() {
                    "none".into()
                } else {
                    there.join(", ")
                }
            ));
        };
        all.remove(at);
    }
    added(zone, all, add, |name| {
        format!("take that away first (`bottle configure --no-git {name}`)")
    })
}

/// `all`, other repos for threads of `repo`, with those at `add` too, each checked. One of the name of
/// one that's gone is that one, moved. One of the name of another that's there is refused, with what
/// `instead` says of the name.
fn added(
    zone: &Zone,
    mut all: Vec<OtherRepo>,
    add: &[String],
    instead: impl Fn(&str) -> String,
) -> Result<Vec<OtherRepo>, String> {
    for given in add {
        let toplevel = repos::toplevel(&expanded(given))?;
        let other = Repo::new(zones::name(&toplevel)?, toplevel);
        // A bottle couldn't check it out without a commit.
        repos::default_start(&other)?;
        repos::check_complete(&other)?;
        // By where their objects are, as a linked worktree is the same repo.
        let objects = repos::objects_dir(&other)?;
        if let Some(own) = zone.repo()
            && objects == repos::objects_dir(&own)?
        {
            return Err(format!(
                "{given} is {} itself, which its threads work in already",
                zone.name
            ));
        }
        let new = OtherRepo {
            name: other.name,
            repo: other.path,
        };
        let mut had = false;
        for one in &mut all {
            if one.is_there() {
                let there = Repo::new("", &one.repo);
                if repos::objects_dir(&there)? == objects {
                    had = true;
                } else if one.name == new.name {
                    return Err(format!(
                        "{given} is called {}, as {} is: {}",
                        new.name,
                        one.repo.display(),
                        instead(&new.name)
                    ));
                }
            } else if one.name == new.name {
                one.repo = new.repo.clone();
                had = true;
            }
        }
        if !had {
            all.push(new);
        }
    }
    Ok(all)
}

/// The other repos the thread has, and those of its own still to come.
pub(super) fn own(thread: &Thread) -> Vec<OtherRepo> {
    let has = |r: &WorkRepo| OtherRepo {
        name: r.name().into(),
        repo: r.repo.clone(),
    };
    let had = thread.repos.iter().map(has);
    had.chain(thread.coming.iter().cloned()).collect()
}

/// The thread with the repos at `add` too, from its next bottle on, checked but not saved. One it has
/// that has moved is where it's now said to be.
pub(super) fn with_added(zone: &Zone, thread: &Thread, add: &[String]) -> Result<Thread, String> {
    let own = own(thread);
    // Those its next bottle gets from the repo's settings can't share a name with one of these either.
    let mut all = own.clone();
    for other in zone.repos()? {
        if !own.iter().any(|o| o.name == other.name) {
            all.push(other);
        }
    }
    added(zone, all, add, |_| {
        format!(
            "thread {} can't have two of a name, and keeps the repos it has",
            thread.name
        )
    })?;
    let mut thread = thread.clone();
    let after = added(zone, own, add, |_| String::new())?;
    moved_to(&mut thread, &after);
    thread.coming = after
        .into_iter()
        .filter(|o| !thread.repos.iter().any(|r| r.name() == o.name))
        .collect();
    Ok(thread)
}

/// Each repo of the thread's that isn't where it was, where `others` has the one of its name.
fn moved_to(thread: &mut Thread, others: &[OtherRepo]) {
    let now = |name: &str| others.iter().find(|o| o.name == name);
    for one in &mut thread.repos {
        if !one.is_there()
            && let Some(now) = now(one.name())
        {
            one.repo = now.repo.clone();
        }
    }
    for one in &mut thread.coming {
        if !one.is_there()
            && let Some(now) = now(&one.name)
        {
            one.repo = now.repo.clone();
        }
    }
}

/// The command that says where the thread's other repo `name` is now: the repo's own, if its settings
/// have it, as other threads can have it too.
pub(super) fn moved_command(zone: &Zone, thread: &Thread, name: &str) -> Result<String, String> {
    Ok(if zone.repos()?.iter().any(|o| o.name == name) {
        "bottle configure --git PATH".into()
    } else {
        format!("bottle configure {} --git PATH", thread.name)
    })
}

/// Have bottle know each of `others` that's there: it has notes that the threads with it share, which are kept by the
/// name it's known by.
pub(super) fn remember(others: &[OtherRepo]) -> Result<(), String> {
    for other in others.iter().filter(|o| o.is_there()) {
        Zone::new(&other.name, &other.repo).remember()?;
    }
    Ok(())
}

/// `path` with its ~ expanded, which a shell doesn't do in `--git=~/app`.
fn expanded(path: &str) -> PathBuf {
    match (path.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => Path::new(&home).join(rest),
        _ => path.into(),
    }
}

/// Save `repo`'s other repos with those at `add` added and those named `remove` taken away, as they
/// are once its lock is held (others_changed). A thread that has one of them where it no longer is
/// has it where it's now said to be. The repos saved, and the names of those threads.
pub fn save_others(
    task: &Task,
    zone: &Zone,
    add: &[String],
    remove: &[String],
) -> Result<(Vec<OtherRepo>, Vec<String>), String> {
    let others = &zone.update_repos(|all| others_changed(zone, all, add, remove))?;
    remember(others)?;
    let mut moved = Vec::new();
    for thread in every(zone)? {
        let mut changed = thread.clone();
        moved_to(&mut changed, others);
        if changed != thread {
            let (held, mut changed) = lock::take(task, zone, &thread, "configured")?;
            moved_to(&mut changed, others);
            save(&held, zone, &changed, Vec::new())?;
            moved.push(thread.name);
        }
    }
    Ok((others.clone(), moved))
}

/// A repo a running thread has been given.
#[derive(Debug, PartialEq)]
pub struct Given {
    pub name: String,
    /// Where it is in the bottle.
    pub path: String,
    /// How much of it there is, in KiB, its files aside: what each snapshot has of it until the
    /// thread's paused and resumed, which mounts it. None if that can't be told.
    pub kib: Option<u64>,
}

/// Give the running thread, whose lock is held, the repos of its own still to come, and their notes:
/// the thread with them. It's as it was if that fails, and they come with its next bottle.
pub(super) fn bring_repos(
    held: &lock::Held,
    engine: &Engine,
    zone: &Zone,
    thread: &Thread,
) -> Result<(Thread, Vec<Given>), String> {
    let has = with_these(engine.task(), zone, thread, Vec::new(), false)?;
    let new = &has.repos[thread.repos.len()..];
    if new.is_empty() {
        return Ok((has, Vec::new()));
    }
    // Saved before the bottle has them: having one it lacks is nothing to undo, if this is killed.
    save(held, zone, &has, Vec::new())?;
    let brought = (|| {
        register_lanes(zone, &has)?;
        let (mut all, checkouts) = mounts(zone, &has)?;
        let work = |path: &str| new.iter().any(|r| r.path == path);
        all.retain(|m| work(&m.path) || new.iter().any(|r| r.notes == m.path));
        let told = if has_it(sidecar_state(engine, &has)?) {
            sidecar_told(zone, &has)?
        } else {
            String::new()
        };
        let context = advice(&has.name, &zone.name, &checkouts, &told);
        engine.add_mounts(&has.bottle, &all, work, &context)
    })();
    if let Err(e) = brought {
        let undoing = engine.task().undoing();
        let undo = || {
            let had = lanes(zone, thread);
            for (path, lane) in lanes(zone, &has) {
                if !had.iter().any(|(had, _)| *had == path) {
                    let _ = lane.forget(&undoing, &path);
                }
            }
            save(held, zone, thread, Vec::new())
        };
        undo().map_err(|undo| format!("{e}; putting {} back also failed: {undo}", thread.name))?;
        return Err(e);
    }
    let given = new
        .iter()
        .map(|r| Given {
            name: r.name().into(),
            path: r.path.clone(),
            kib: size(engine, &has, &r.path),
        })
        .collect();
    Ok((has, given))
}

/// How big the .git of the checkout at `path` is, in KiB.
fn size(engine: &Engine, thread: &Thread, path: &str) -> Option<u64> {
    let du = ["du", "-sk", &format!("{path}/.git")].map(String::from);
    let said = engine.run(&thread.bottle, &du, None, false).ok()?.stdout;
    said.split_whitespace().next()?.parse().ok()
}

/// The thread with the repos its next bottle has: those it had, those it was given of its own, and those
/// of its repo's settings that it hasn't. One of these that isn't there is refused for a `new` thread,
/// and left out, saying so, for one that has work to go on with.
pub(super) fn with_others(
    task: &Task,
    zone: &Zone,
    thread: &Thread,
    new: bool,
) -> Result<Thread, String> {
    if thread.broker {
        return Ok(thread.clone());
    }
    with_these(task, zone, thread, zone.repos()?, new)
}

/// As with_others, `settings` those of its repo's settings.
fn with_these(
    task: &Task,
    zone: &Zone,
    thread: &Thread,
    settings: Vec<OtherRepo>,
    new: bool,
) -> Result<Thread, String> {
    let mut thread = thread.clone();
    let coming = std::mem::take(&mut thread.coming);
    let own = coming.len();
    for (n, other) in coming.into_iter().chain(settings).enumerate() {
        let has = |r: &WorkRepo| r.name() == other.name || r.repo == other.repo;
        if thread.repos.iter().any(has) {
            continue;
        }
        if !other.is_there() && n < own {
            crate::task::say!(
                task,
                "threads",
                "bottle: thread {name}'s other repo {} isn't at {} any more, so it's left out: say where it is \
                 with `{}`, and it comes with the thread's next bottle",
                other.name,
                other.repo.display(),
                moved_command(zone, &thread, &other.name)?,
                name = thread.name,
            );
            thread.coming.push(other);
            continue;
        }
        if !other.is_there() {
            let gone = format!(
                "{}'s other repo {} isn't at {} any more: say where it is with `bottle configure --git PATH`, \
                 or take it away with `bottle configure --no-git {}`",
                zone.name,
                other.name,
                other.repo.display(),
                other.name
            );
            if new {
                return Err(gone);
            }
            crate::task::say!(task, "threads", "bottle: {gone}");
            continue;
        }
        let mut taken = vec![thread.workspace.as_str()];
        taken.extend(thread.repos.iter().map(|r| r.path.as_str()));
        let path = place(WORKSPACE, &other.name, &taken);
        let mut taken = vec![thread.repo_notes.as_str()];
        taken.extend(thread.repos.iter().map(|r| r.notes.as_str()));
        let notes = place(notes::REPO_MOUNT, &other.name, &taken);
        thread.repos.push(WorkRepo {
            path,
            repo: other.repo,
            notes,
        });
    }
    Ok(thread)
}

/// Of `names`, those of other repos' threads (`<repo key>/<thread>`, lanes::Lane::of_repos) that
/// there are, archived or not. One is there if its repo has it or `repo` still has the remote for
/// its lane, which goes with the thread: either will do, since a repo that was moved can't be asked.
pub fn of_other_repos<'a>(zone: &Zone, names: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let there = |name: &str| {
        let Some((key, thread)) = name.split_once('/') else {
            return false;
        };
        let remote = Lane::of_repos(key, thread).remote().to_string();
        // Whether there's a record, not whether it can be read: one that can't is still there.
        succeeds(
            &["config", "--get", &format!("remote.{remote}.url")],
            Some(&zone.path),
        ) || (is_name(thread)
            && zones::known()
                .iter()
                .any(|r| r.key() == key && store::current_slot(&directory(r, thread)).is_some()))
    };
    names
        .into_iter()
        .filter(|name| there(name))
        .map(String::from)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_checkout_is_in_the_first_root_that_isnt_one_and_has_none_of_its_name() {
        let at = |taken: &[&str]| place(WORKSPACE, "app", taken);
        assert_eq!(at(&[]), "/workspace/app");
        assert_eq!(at(&["/workspace/tool"]), "/workspace/app");
        // A thread from before.
        assert_eq!(at(&["/workspace"]), "/workspace2/app");
        assert_eq!(at(&["/workspace", "/workspace2/tool"]), "/workspace2/app");
        // Its own repo and another, both called app.
        assert_eq!(at(&["/workspace/app"]), "/workspace2/app");
    }
}
