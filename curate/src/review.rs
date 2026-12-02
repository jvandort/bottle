//! `curate review <branch>`: put the review you're in down, and read another.
//!
//! The one you're in is paused, not ended. It goes back to write mode, which parks its approvals
//! in their index file and their ref, and a paused fixup stays where it was, under its session.
//! Then the named branch is checked out and its review opened in read mode, begun first if it has
//! none, as `start` would. Coming back is the same command with the first branch.
//!
//! Nothing moves unless all of it can. Changes in your files that the working line you're leaving
//! doesn't have (edited, staged, or new) would travel with you onto the other branch and show up
//! as unread there, so they refuse the switch, and you're left exactly where you were. Every
//! question is asked before anything moves, too, so cancelling one changes nothing.

use std::fs;

use crate::branches::{branch_name, fetch, local_for, remotes, switch_to, to_review};
use crate::error::{Refused, Result};
use crate::gitcmd::{Git, Objects};
use crate::modes::switch_mode;
use crate::pick::choose;
use crate::start::{begin, clean_line_for, prepare};
use crate::state::{Mode, Repo, named, short};
use crate::ui::{ask_for_base, interactive, uninterrupted};

pub fn review(repo: &Repo, args: &[String]) -> Result<i32> {
    let mut from_arg = None;
    let mut names = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--from" {
            i += 1;
            from_arg =
                Some(args.get(i).cloned().ok_or_else(|| {
                    Refused("--from needs the base the clean line starts at".into())
                })?);
        } else {
            names.push(args[i].clone());
        }
        i += 1;
    }
    if let Some(extra) = names.get(1) {
        return Err(Refused(format!("unexpected argument: {extra}")));
    }

    let chosen = if let Some(name) = names.first() {
        resolve(name, &repo.objects)?
    } else if interactive() {
        fetch(None);
        let rows = to_review(repo);
        if rows.is_empty() {
            return Err(Refused("no branches to review".into()));
        }
        let head = repo.head();
        let cursor = rows
            .iter()
            .position(|r| r.value.as_deref() == Some(head.as_str()))
            .unwrap_or(0);
        let header = ["Review which branch?".to_string(), String::new()];
        choose(
            &header,
            rows,
            cursor,
            None,
            "cancelled; nothing was changed",
        )?
    } else {
        return Err(Refused(
            "which branch? `curate review <branch>`. To read the review you are in, `curate read`."
                .into(),
        ));
    };
    if repo.clean_lines().contains(&chosen) {
        return Err(Refused(format!(
            "{} is a clean line; review the branch it was made from",
            named(&chosen)
        )));
    }
    let (local, tip) = local_for(&chosen, &repo.objects, Some("curate review"))?;

    let moving = local != repo.head();
    if moving {
        let pending = unwritten(repo)?;
        if !pending.is_empty() {
            let more = if pending.len() > 5 {
                format!(" and {} more", pending.len() - 5)
            } else {
                String::new()
            };
            let shown = pending
                .iter()
                .take(5)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ");
            return Err(Refused(format!(
                "your files have changes the working line doesn't: {shown}{more}.\n\
                 Commit them in write mode first; nothing has moved."
            )));
        }
    }

    let target = repo.sessions().into_iter().find(|s| s.working == local);
    let mut beginning = None;
    if target.is_none() {
        // Asked now, before anything moves, and once nothing will refuse the answer.
        clean_line_for(repo, &local, None)?;
        let base = match from_arg.filter(|f| !f.is_empty()) {
            Some(base) => Some(base),
            None if interactive() => Some(ask_for_base(&tip, &repo.objects, &repo.clean_lines())?),
            None => None,
        };
        let Some(base) = base else {
            return Err(Refused(format!(
                "{} has no review yet. Where does its clean line start? `curate review {} --from <base>`",
                named(&local),
                short(&local)
            )));
        };
        beginning = Some(prepare(repo, &local, Some(&base), None, None)?);
    } else if from_arg.is_some_and(|f| !f.is_empty()) {
        return Err(Refused(format!(
            "{} has a review already; --from begins one",
            named(&local)
        )));
    }

    let leaving = repo.session();
    let was_reading = leaving.is_some() && repo.mode() == Mode::Read;
    uninterrupted(|| -> Result<()> {
        if moving {
            if was_reading {
                // Parks the approvals: the review is paused.
                switch_mode(repo, Mode::Write)?;
            }
            if let Err(error) = switch_to(&local, &chosen, &tip, &repo.objects) {
                if was_reading {
                    switch_mode(repo, Mode::Read)?;
                }
                return Err(error);
            }
            // HEAD names the review now, or none.
            repo.recover()?;
        }
        if let Some(beginning) = beginning {
            begin(repo, beginning, true)?;
        }
        switch_mode(repo, Mode::Read)?;
        Ok(())
    })?;
    let paused = match &leaving {
        Some(leaving) if moving => format!("; the review of {} is paused", named(&leaving.working)),
        _ => String::new(),
    };
    crate::say!("curate: reading {}{paused}.", named(&local));
    Ok(0)
}

/// The branch `name` means: a local one, a remote one by its full name (origin/x), or the one
/// remote branch called that.
fn resolve(name: &str, objects: &Objects) -> Result<String> {
    for reference in [format!("refs/heads/{name}"), format!("refs/remotes/{name}")] {
        if objects.rev(&reference).is_some() {
            return Ok(reference);
        }
    }
    let known = remotes();
    let refs = Git::new(["for-each-ref", "--format=%(refname)", "refs/remotes/"])
        .run()
        .text();
    let matches: Vec<&str> = refs
        .split_whitespace()
        .filter(|r| !r.ends_with("/HEAD") && branch_name(r, known) == name)
        .collect();
    match matches[..] {
        [one] => Ok(one.into()),
        [] => Err(Refused(format!("no branch named {name}"))),
        _ => Err(Refused(format!(
            "{name} is on more than one remote: {}. Name one.",
            matches
                .iter()
                .map(|m| short(m))
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

/// What your files have that the working line doesn't: edits, staged or not, deletions, and
/// untracked files. In write mode that's `git status`. In read mode the live index is the
/// approved set, so the working line is read into an index of its own to compare against.
fn unwritten(repo: &Repo) -> Result<Vec<String>> {
    let session = repo.session();
    let Some(session) = session.filter(|_| repo.mode() == Mode::Read) else {
        let out = Git::new(["status", "--porcelain=v1", "-z", "--untracked-files=normal"])
            .run()
            .text();
        return Ok(out
            .split('\0')
            .filter(|e| !e.is_empty())
            .map(|e| e.get(3..).unwrap_or("").to_string())
            .collect());
    };
    let scratch = repo.state.join("unwritten.index");
    let found = (|| -> Result<(String, String)> {
        repo.index_of(&session.working, &scratch)?;
        Git::new(["update-index", "--refresh", "-q"])
            .index(&scratch)
            .run();
        let changed = Git::new(["diff-files", "--name-only", "-z"])
            .index(&scratch)
            .run()
            .text();
        let new = Git::new(["ls-files", "--others", "--exclude-standard", "-z"])
            .index(&scratch)
            .run()
            .text();
        Ok((changed, new))
    })();
    let _ = fs::remove_file(&scratch);
    let (changed, new) = found?;
    let mut paths: Vec<String> = changed
        .split('\0')
        .chain(new.split('\0'))
        .filter(|p| !p.is_empty())
        .map(String::from)
        .collect();
    paths.sort();
    Ok(paths)
}
