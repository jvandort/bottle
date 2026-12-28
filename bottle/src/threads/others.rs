//! The other repos a repo's threads work in (`bottle configure --git`). The repo's settings say which
//! ones a bottle made from now on has, and a thread can be given more of its own. What a thread has is
//! in its own record, added as a bottle is made for it: one taken out of the settings is still one that
//! the threads with it have.

use std::path::{Path, PathBuf};

use crate::notes;
use crate::repos::{self, OtherRepo, Repo};

use super::record::{WorkRepo, every};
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

/// `repo`'s other repos with those at `add` added and those named `remove` taken away, checked but
/// not saved.
///
/// One of the name of one that's gone is that one, moved.
pub fn others_changed(
    repo: &Repo,
    add: &[String],
    remove: &[String],
) -> Result<Vec<OtherRepo>, String> {
    let mut all = repo.repos()?;
    for name in remove {
        let Some(at) = all.iter().position(|r| r.name == *name) else {
            let there: Vec<&str> = all.iter().map(|r| r.name.as_str()).collect();
            return Err(format!(
                "{} has no other repo {name} to take away (it has: {})",
                repo.name,
                if there.is_empty() {
                    "none".into()
                } else {
                    there.join(", ")
                }
            ));
        };
        all.remove(at);
    }
    added(repo, all, add, |name| {
        format!("take that away first (`bottle configure --no-git {name}`)")
    })
}

/// `all`, other repos for threads of `repo`, with those at `add` too, each checked. One of the name of
/// one that's gone is that one, moved. One of the name of another that's there is refused, with what
/// `instead` says of the name.
fn added(
    repo: &Repo,
    mut all: Vec<OtherRepo>,
    add: &[String],
    instead: impl Fn(&str) -> String,
) -> Result<Vec<OtherRepo>, String> {
    for given in add {
        let toplevel = repos::toplevel(&expanded(given))?;
        let other = Repo::new(repos::name(&toplevel)?, toplevel);
        // A bottle couldn't check it out without a commit.
        repos::default_start(&other)?;
        repos::check_complete(&other)?;
        // By where their objects are, as a linked worktree is the same repo.
        let objects = repos::objects_dir(&other)?;
        if objects == repos::objects_dir(repo)? {
            return Err(format!(
                "{given} is {} itself, which its threads work in already",
                repo.name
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
pub(super) fn with_added(repo: &Repo, thread: &Thread, add: &[String]) -> Result<Thread, String> {
    let own = own(thread);
    // Those its next bottle gets from the repo's settings can't share a name with one of these either.
    let mut all = own.clone();
    for other in repo.repos()? {
        if !own.iter().any(|o| o.name == other.name) {
            all.push(other);
        }
    }
    added(repo, all, add, |_| {
        format!(
            "thread {} can't have two of a name, and keeps the repos it has",
            thread.name
        )
    })?;
    let mut thread = thread.clone();
    let after = added(repo, own, add, |_| String::new())?;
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
pub(super) fn moved_command(repo: &Repo, thread: &Thread, name: &str) -> Result<String, String> {
    Ok(if repo.repos()?.iter().any(|o| o.name == name) {
        "bottle configure --git PATH".into()
    } else {
        format!("bottle configure {} --git PATH", thread.name)
    })
}

/// Have bottle know each of `others` that's there: it has notes that the threads with it share, which are kept by the
/// name it's known by.
pub(super) fn remember(others: &[OtherRepo]) -> Result<(), String> {
    for other in others.iter().filter(|o| o.is_there()) {
        Repo::new(&other.name, &other.repo).remember()?;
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

/// Save `others` as `repo`'s other repos. A thread that has one of them where it no longer is has it
/// where it's now said to be: the names of those threads.
pub fn save_others(repo: &Repo, others: &[OtherRepo]) -> Result<Vec<String>, String> {
    repo.save_repos(others)?;
    remember(others)?;
    let mut moved = Vec::new();
    for thread in every(repo)? {
        let mut changed = thread.clone();
        moved_to(&mut changed, others);
        if changed != thread {
            let (_held, mut changed) = lock::take(repo, &thread, "configured")?;
            moved_to(&mut changed, others);
            save(repo, &changed, Vec::new())?;
            moved.push(thread.name);
        }
    }
    Ok(moved)
}

/// The thread with the repos its next bottle has: those it had, those it was given of its own, and those
/// of its repo's settings that it hasn't. One of these that isn't there is refused for a `new` thread,
/// and left out, saying so, for one that has work to go on with.
pub(super) fn with_others(repo: &Repo, thread: &Thread, new: bool) -> Result<Thread, String> {
    let mut thread = thread.clone();
    if thread.broker {
        return Ok(thread);
    }
    let coming = std::mem::take(&mut thread.coming);
    let own = coming.len();
    for (n, other) in coming.into_iter().chain(repo.repos()?).enumerate() {
        let has = |r: &WorkRepo| r.name() == other.name || r.repo == other.repo;
        if thread.repos.iter().any(has) {
            continue;
        }
        if !other.is_there() && n < own {
            crate::log::say!(
                "threads",
                "bottle: thread {name}'s other repo {} isn't at {} any more, so it's left out: say where it is \
                 with `{}`, and it comes with the thread's next bottle",
                other.name,
                other.repo.display(),
                moved_command(repo, &thread, &other.name)?,
                name = thread.name,
            );
            thread.coming.push(other);
            continue;
        }
        if !other.is_there() {
            let gone = format!(
                "{}'s other repo {} isn't at {} any more: say where it is with `bottle configure --git PATH`, \
                 or take it away with `bottle configure --no-git {}`",
                repo.name,
                other.name,
                other.repo.display(),
                other.name
            );
            if new {
                return Err(gone);
            }
            crate::log::say!("threads", "bottle: {gone}");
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
