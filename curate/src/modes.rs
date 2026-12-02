//! The mode switch: two renames and a symbolic-ref, and no file moves.

use std::fs::{self, OpenOptions};
use std::io::ErrorKind;

use crate::error::{Refused, Result};
use crate::gitcmd::{Git, git};
use crate::state::{Repo, named, shown};

/// What `switch_mode` says when there's no review here to switch into. The caller can offer to
/// start one.
pub const NO_REVIEW: &str = "no review here. Start one with `curate start --from <base>`.";

pub fn switch_mode(repo: &Repo, to: &str) -> Result<i32> {
    // The one place this is checked. Every command starts consistent, since cli re-anchors on
    // HEAD first. This is for the switches commands make part way through, after git has run,
    // right before the indexes move.
    repo.require_consistent()?;
    let Some(session) = repo.session() else {
        return Err(Refused(NO_REVIEW.into()));
    };
    let from = repo.mode();
    if from == to {
        session.record(repo, &from)?;
        return Ok(0);
    }

    let target = if to == "review" {
        &session.clean
    } else {
        &session.working
    };
    if repo.objects.rev(target).is_none() {
        return Err(Refused(format!("{} does not exist", named(target))));
    }
    // The approved set, before it moves. Only reading can have changed it since it was last
    // recorded. In write mode it sits parked, untouched.
    if from == "review" {
        session.record(repo, &from)?;
    }
    if !session.index(to).exists() {
        session.rebuild(repo, to)?;
    }

    let live = repo.gitdir.join("index");
    let lock = repo.gitdir.join("index.lock");
    // git's own lock, so an editor running git in the background can't race this.
    match OpenOptions::new().write(true).create_new(true).open(&lock) {
        Ok(_) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            return Err(Refused(
                "another git process holds .git/index.lock; try again".into(),
            ));
        }
        Err(error) => return Err(error.into()),
    }
    let parked = session.index(if from == "write" || from == "review" {
        &from
    } else {
        "write"
    });
    let moved = (|| -> Result<()> {
        if live.exists() {
            fs::rename(&live, &parked)?;
        }
        // Renames, which are atomic, and free.
        fs::rename(session.index(to), &live)?;
        let message = format!("curate: {} mode", shown(to));
        if let Err(error) = git(["symbolic-ref", "-m", &message, "HEAD", target]) {
            // Every other failure here leaves HEAD and the recorded mode disagreeing, which the
            // invariant catches. This one wouldn't, since the live index would already be the
            // other mode's. Undo the renames rather than leave that behind.
            fs::rename(&live, session.index(to))?;
            if parked.exists() {
                fs::rename(&parked, &live)?;
            }
            return Err(error);
        }
        Ok(())
    })();
    let _ = fs::remove_file(&lock);
    moved?;

    // Rebuild the stat cache. No files move.
    Git::new(["update-index", "--refresh", "-q"]).run();
    repo.set_state(to, &session)?;
    // Not recorded again: a switch moves the approved set, it never changes it.
    Ok(0)
}
