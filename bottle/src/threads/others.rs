//! The other repos a repo's threads work in (`bottle configure --git`). The repo's settings say which
//! ones a bottle made from now on has. What a thread has is in its own record, added as a bottle is
//! made for it: one taken out of the settings is still one that the threads with it have.

use std::path::{Path, PathBuf};

use crate::notes;
use crate::repos::{self, OtherRepo, Repo};

use super::record::{WorkRepo, every};
use super::{Thread, WORKSPACE, save};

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
    for given in add {
        let toplevel = repos::toplevel(&expanded(given))?;
        let other = Repo::new(repos::name(&toplevel)?, toplevel);
        // A bottle couldn't check it out without a commit.
        repos::default_start(&other)?;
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
                        "{given} is called {name}, as {} is: take that away first (`bottle configure --no-git {name}`)",
                        one.repo.display(),
                        name = new.name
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
    for other in others {
        // It has notes that these threads share, which are kept by the name it's known by.
        Repo::new(&other.name, &other.repo).remember()?;
    }
    let mut moved = Vec::new();
    for thread in every(repo)? {
        let mut changed = thread.clone();
        for one in &mut changed.repos {
            if !one.is_there()
                && let Some(now) = others.iter().find(|o| o.name == one.name())
            {
                one.repo = now.repo.clone();
            }
        }
        if changed != thread {
            save(repo, &changed, Vec::new())?;
            moved.push(thread.name);
        }
    }
    Ok(moved)
}

/// The thread with the repos its next bottle has: those it had, and those of its repo's settings that
/// it hasn't. One of these that isn't there is refused for a `new` thread, and left out, saying so,
/// for one that has work to go on with.
pub(super) fn with_others(repo: &Repo, thread: &Thread, new: bool) -> Result<Thread, String> {
    let mut thread = thread.clone();
    if thread.broker {
        return Ok(thread);
    }
    for other in repo.repos()? {
        let has = |r: &WorkRepo| r.name() == other.name || r.repo == other.repo;
        if thread.repos.iter().any(has) {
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
