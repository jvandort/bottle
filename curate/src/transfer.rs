//! `curate transfer`: carry the review you're in over to a branch that replaced its working line.
//!
//! Five steps, the first four of which write nothing you'd have to undo: fetch, choose the new
//! line, choose its base, check nothing is in the way, and only then switch to it and copy the
//! review, coming back in the mode you left. Cancelling either list leaves everything as it was.

use crate::args::Args;
use crate::branches::{branches, fetch, local_for, remote_of, remotes, switch_to};
use crate::carry::{choose_base, names_for};
use crate::error::{Refused, Result};
use crate::gitcmd::Refs;
use crate::modes::switch_mode;
use crate::pick::{Row, choose};
use crate::start::{begin, prepare};
use crate::state::{Mode, Repo, Session, named, short};
use crate::ui::{interactive, uninterrupted};

/// The working line's remote, and the old base's. None means all of them: with no remote to go
/// on, it isn't obvious which one has the new line.
fn remotes_to_fetch(
    repo: &Repo,
    source: &Session,
    head: &str,
    refs: &Refs,
) -> Result<Option<Vec<String>>> {
    let Some(first) = remote_of(repo, &source.working, Some(refs)) else {
        return Ok(None);
    };
    let mut wanted = vec![first];
    for name in names_for(
        repo,
        &source.base,
        source,
        head,
        &mut Default::default(),
        Some(refs),
    )? {
        let branch = name
            .split('~')
            .next()
            .unwrap_or("")
            .split('^')
            .next()
            .unwrap_or("");
        let remote = if repo.objects.rev(&format!("refs/heads/{branch}")).is_some() {
            remote_of(repo, branch, Some(refs))
        } else {
            remotes(repo)
                .iter()
                .find(|x| branch.starts_with(&format!("{x}/")))
                .cloned()
        };
        if let Some(remote) = remote
            && !wanted.contains(&remote)
        {
            wanted.push(remote);
        }
    }
    Ok(Some(wanted))
}

fn choose_line(
    repo: &Repo,
    source: &Session,
    fetched: Option<&[String]>,
    refs: &Refs,
) -> Result<String> {
    let up = refs.full(&format!("{}@{{upstream}}", short(&source.working)));
    let mut skip = repo.clean_lines();
    skip.push(source.working.clone());
    skip.push(up);
    let mut rows = match fetched {
        None => branches(repo, &["refs/remotes/"], &skip),
        Some(fetched) => fetched
            .iter()
            .take(1)
            .flat_map(|remote| branches(repo, &[&format!("refs/remotes/{remote}/")], &skip))
            .collect(),
    };
    // Only if it's asked for, which is after this command has returned the repo it was lent. So
    // what lists them is a repo of its own, made then.
    let runner = repo.runner.clone();
    rows.push(Row::new(vec!["<show local>".into()], None).expand(move || {
        let Ok(repo) = Repo::with(runner.clone()) else {
            return Vec::new();
        };
        let local = branches(&repo, &["refs/heads/"], &skip);
        if local.is_empty() {
            vec![Row::new(vec!["(no other local branches)".into()], None)]
        } else {
            local
        }
    }));
    let header = [
        format!("Transfer the review of {} to:", named(&source.working)),
        String::new(),
    ];
    choose(&header, rows, 0, None, "cancelled; nothing was created")
}

pub fn transfer(repo: &Repo, args: &Args) -> Result<i32> {
    let Some(source) = repo.session() else {
        return Err(Refused(
            "no review here to transfer. `curate list` shows them.".into(),
        ));
    };
    if source.fixup_pending() {
        return Err(Refused(
            "a fixup is paused on a conflict. Finish it or abort it before transferring the review.".into(),
        ));
    }

    // Planning reads the refs once, before the fetch and again after it.
    let which = remotes_to_fetch(repo, &source, &source.working, &Refs::new(&repo.runner))?;
    fetch(repo, which.as_deref());
    let refs = Refs::new(&repo.runner);
    let chosen = if let Some(name) = args.first() {
        let chosen = if repo.objects.rev(&format!("refs/heads/{name}")).is_some() {
            format!("refs/heads/{name}")
        } else {
            refs.full(name)
        };
        if !(chosen.starts_with("refs/heads/") || chosen.starts_with("refs/remotes/")) {
            return Err(Refused(format!("no branch {name}")));
        }
        chosen
    } else if interactive() {
        choose_line(repo, &source, which.as_deref(), &refs)?
    } else {
        return Err(Refused("which branch? `curate transfer <branch>`".into()));
    };

    let (local, tip) = local_for(repo, &chosen, Some("curate transfer"))?;
    if local == source.working {
        return Err(Refused(format!(
            "that is {}, the branch under review already",
            named(&local)
        )));
    }
    if repo.clean_lines().contains(&local) {
        return Err(Refused(format!(
            "{} is the clean line of a review",
            named(&local)
        )));
    }
    if repo.sessions().iter().any(|s| s.working == local) {
        return Err(Refused(format!(
            "{} has a review already: `git switch {} && curate read`",
            named(&local),
            short(&local)
        )));
    }
    // Everything start would check, and the copy itself, before anything moves. A copy refused
    // after the switch would leave you on the new branch with no review to transfer again.
    let base = choose_base(repo, &source, &tip, Some(&refs))?;
    let beginning = prepare(repo, &local, Some(&base), None, Some(source))?;

    // Every question is answered. From here on, things change, and stopping between the switch
    // and the copy would leave the same, so nothing stops it.
    uninterrupted(|| -> Result<i32> {
        let mode = repo.mode();
        if mode == Mode::Read {
            switch_mode(repo, Mode::Write)?;
        }
        if let Err(error) = switch_to(repo, &local, &chosen, &tip) {
            // The branch is back as it was. Put the review back with it.
            if mode == Mode::Read {
                switch_mode(repo, Mode::Read)?;
            }
            return Err(error);
        }
        begin(repo, beginning, false)?;
        if mode == Mode::Read {
            switch_mode(repo, Mode::Read)?;
        }
        Ok(0)
    })
}
