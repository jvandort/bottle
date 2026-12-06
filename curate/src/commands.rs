//! Reporting on reviews, and forgetting them.

use crate::args::Args;
use crate::base::left_behind;
use crate::branches::local_name;
use crate::carry::names_for;
use crate::error::{Refused, Result};
use crate::gitcmd::only_on;
use crate::hooks::{foreign, me};
use crate::modes::switch_mode;
use crate::review::resolve;
use crate::state::{Mode, Repo, Session, abbrev, named, short};

/// What's wrong that curate can't put right by itself.
///
/// Deliberately short. A malformed version stamp is refused before anything gets this far, and
/// everything derived (index caches, hooks naming a curate that moved, an older state layout)
/// repairs itself on any command. What's left is damage done to git: a branch a review needs,
/// deleted, or a hook of your own sitting where curate's has to go.
fn problems(repo: &Repo) -> Vec<String> {
    let mut wrong = Vec::new();
    let theirs = foreign(repo);
    if !theirs.is_empty() {
        // git-lfs ships a post-checkout and a post-commit, so a hook of your own sitting here is
        // the ordinary case, not the odd one.
        let plural = if theirs.len() > 1 {
            "hooks are"
        } else {
            "hook is"
        };
        let cost = if theirs.contains(&"post-index-change") {
            "an approval only reaches the ref at your next curate command, rather\nthan the instant you stage it"
        } else {
            "curate cannot tell you when something moves HEAD out\nfrom under a review"
        };
        let each = if theirs.len() > 1 { "each" } else { "it" };
        let me = me();
        let lines: Vec<String> = theirs
            .iter()
            .map(|name| format!("  {me} hook {name} \"$@\""))
            .collect();
        wrong.push(format!(
            "your own {} {plural} in the way, so curate's is not installed there.\nSo {cost}. \
             Chain it by adding to {each}:\n{}",
            theirs.join(", "),
            lines.join("\n")
        ));
    }
    for s in repo.sessions() {
        if left_behind(repo, &s) {
            wrong.push(format!(
                "{} was rewritten, and its review's base {} isn't in it any more.\n\
                 Reading it asks which base it has now: `curate review {}`.",
                named(&s.working),
                abbrev(&s.base, 8),
                short(&s.working)
            ));
        }
        // Both are recoverable. Deleting a branch takes its reflog, but commits made on it are
        // still in HEAD's, and the objects outlive the ref until gc.
        for (line, name) in [(&s.clean, "clean"), (&s.working, "working")] {
            if repo.objects.rev(line).is_some() {
                continue;
            }
            let other = if name == "clean" {
                &s.working
            } else {
                &s.clean
            };
            wrong.push(format!(
                "{}: its {name} line {} no longer exists.\n`git reflog` still has its commits, so \
                 `git branch {} <oid>` puts it back;\n`curate drop {}` forgets the review instead. \
                 Either way what you approved is safe in {}.",
                short(other),
                named(line),
                short(line),
                short(&s.working),
                s.reference()
            ));
        }
    }
    wrong
}

/// The base as a person would recognise it: what it's called, if anything calls it anything,
/// and what it says.
fn based_on(repo: &Repo, session: &Session) -> Result<String> {
    let names = names_for(
        repo,
        &session.base,
        session,
        &session.working,
        &mut Default::default(),
        None,
    )?;
    let called = if names.is_empty() {
        String::new()
    } else {
        format!(" ({})", names.join(", "))
    };
    let subject = repo.objects.subject(&session.base);
    Ok(format!("{}{called} {subject}", abbrev(&session.base, 8)))
}

pub fn status(repo: &Repo, args: &Args) -> Result<i32> {
    let porcelain = args.has("--porcelain");
    if let Some(name) = args.first() {
        return status_of(repo, name, porcelain);
    }
    let wrong = problems(repo);
    let session = repo.session();
    let consistent = repo.consistent();
    let mode = if consistent {
        repo.mode().to_string()
    } else {
        "away".into()
    };
    let fixup = if session.as_ref().is_some_and(Session::fixup_pending) {
        "pending"
    } else {
        "none"
    };
    let mut fields: Vec<(&str, String)> = vec![("mode", mode.clone())];
    if let Some(session) = &session {
        fields.push(("clean", session.clean.clone()));
        fields.push(("working", session.working.clone()));
        fields.push(("base", session.base.clone()));
        fields.push(("fixup", fixup.into()));
    }
    fields.push(("consistent", if consistent { "yes" } else { "no" }.into()));
    if session.is_none() {
        fields.push(("fixup", fixup.into()));
    }
    fields.push((
        "hooks",
        if foreign(repo).is_empty() {
            "ok"
        } else {
            "partial"
        }
        .into(),
    ));
    fields.push(("problems", wrong.len().to_string()));

    if porcelain {
        for (key, value) in fields {
            say!("{key}={value}");
        }
        return Ok(0);
    }

    match &session {
        None => say!("curate: no review here. `curate start --from <base>` begins one."),
        Some(session) => {
            say!("mode:            {mode}");
            say!("working branch:  {}", short(&session.working));
            say!("clean branch:    {}", short(&session.clean));
            say!("base:            {}", based_on(repo, session)?);
            if fixup == "pending" {
                say!(
                    "fixup:           paused on a conflict -- `curate resolve`, then `curate fixup --continue`"
                );
            }
            if !consistent {
                let expected = repo
                    .expected_head(Some(session), repo.mode())
                    .unwrap_or_default();
                say!(
                    "\nHEAD is {}, not {}: something moved it out from under the review.\n\
                     The approved set is safe in {}.",
                    repo.here(),
                    named(&expected),
                    session.reference()
                );
            } else {
                say!("\n`git status` is the review: unstaged is what you have not read yet.");
            }
        }
    }
    for line in wrong {
        let mut lines = line.split('\n');
        say!("WRONG:   {}", lines.next().unwrap_or(""));
        for more in lines {
            say!("         {more}");
        }
    }
    Ok(0)
}

/// The review of the branch named, the one you're in or not: found as `review` would find it, so
/// a remote branch by the local branch it's read on. Nothing for a branch with no review, which
/// is a script's answer to whether it has one.
fn status_of(repo: &Repo, name: &str, porcelain: bool) -> Result<i32> {
    let local = local_name(repo, &resolve(repo, name)?)?;
    let Some(session) = repo
        .sessions()
        .into_iter()
        .find(|s| s.working == local || s.clean == local)
    else {
        if !porcelain {
            say!("curate: {} has no review.", named(&local));
        }
        return Ok(0);
    };
    let current = repo
        .session()
        .is_some_and(|active| active.slug == session.slug);
    let fixup = if session.fixup_pending() {
        "pending"
    } else {
        "none"
    };
    if porcelain {
        say!("working={}", session.working);
        say!("clean={}", session.clean);
        say!("base={}", session.base);
        say!("fixup={fixup}");
        say!("current={}", if current { "yes" } else { "no" });
        return Ok(0);
    }
    say!("working branch:  {}", short(&session.working));
    say!("clean branch:    {}", short(&session.clean));
    say!("base:            {}", based_on(repo, &session)?);
    if fixup == "pending" {
        say!("fixup:           paused on a conflict");
    }
    if current {
        say!("\nThe review you are in.");
    } else {
        say!(
            "\nPaused. `curate review {}` goes back to it.",
            short(&session.working)
        );
    }
    Ok(0)
}

/// Every review. With --porcelain, for a program: a line each, its fields split by tabs (a
/// refname can't hold one), in this order, with any added later after them:
///
/// ```text
/// id  working  clean  base  approvals  current  fixup
/// ```
///
/// `working` and `clean` are full refnames, which may no longer exist. `approvals` is the ref
/// holding the approved set. `current` is yes or no, and `fixup` pending or none. Nothing at all
/// for no reviews. Read from curate's own files: it runs no git.
pub fn list(repo: &Repo, args: &Args) -> Result<i32> {
    let sessions = repo.sessions();
    let active = repo.session();
    if args.has("--porcelain") {
        for s in sessions {
            let current = active.as_ref().is_some_and(|a| a.slug == s.slug);
            say!(
                "{}\t{}\t{}\t{}\t{}\t{}\t{}",
                s.id,
                s.working,
                s.clean,
                s.base,
                s.reference(),
                if current { "yes" } else { "no" },
                if s.fixup_pending() { "pending" } else { "none" }
            );
        }
        return Ok(0);
    }
    if sessions.is_empty() {
        say!("no reviews");
        return Ok(0);
    }
    for s in sessions {
        let here = if active.as_ref().is_some_and(|a| a.slug == s.slug) {
            "*"
        } else {
            " "
        };
        let paused = if s.fixup_pending() {
            "  (fixup paused)"
        } else {
            ""
        };
        say!(
            "{here} {} -> {}{paused}",
            short(&s.working),
            short(&s.clean)
        );
    }
    Ok(0)
}

pub fn drop(repo: &Repo, args: &Args) -> Result<i32> {
    // By its id, as `list --porcelain` gives it: the review meant, whatever its branches are
    // called now.
    let id = args.value("--id");
    if id.is_some() && args.first().is_some() {
        return Err(Refused("drop takes a branch or --id, not both".into()));
    }
    let name = match (id, args.first()) {
        (Some(id), _) => id.to_string(),
        (None, first) => match first {
            Some(name) => name.to_string(),
            // No name means the review you're standing in: the one HEAD names, since every command
            // re-anchors on HEAD before it runs.
            None => match repo.session() {
                Some(active) => active.working,
                None => {
                    let here = repo
                        .head()
                        .map_or_else(|| "HEAD".into(), |head| named(&head));
                    return Err(Refused(format!(
                        "{here} is in no review. `curate list` shows them; `curate drop <branch>` forgets one."
                    )));
                }
            },
        },
    };
    for s in repo.sessions() {
        let named_by = match id {
            Some(id) => s.id == id,
            None => [
                short(&s.clean),
                s.clean.as_str(),
                short(&s.working),
                s.working.as_str(),
            ]
            .contains(&name.as_str()),
        };
        if !named_by {
            continue;
        }
        if repo.session().is_some_and(|active| active.slug == s.slug)
            && repo.mode() == Mode::Read
            && repo.consistent()
        {
            // You can't drop the review you're standing in, since the index being dropped is the
            // live one. Do it rather than refuse.
            switch_mode(repo, Mode::Write)?;
            say!(
                "curate: left read mode; HEAD is {} again.",
                named(&s.working)
            );
        }
        // The clean branch is curate's to delete unless deleting it loses something: a commit
        // approved onto it that no other ref has. A copied review starts with commits on it, but
        // the review it was copied from still has them, so those aren't lost.
        let tip = repo.objects.rev(&s.clean);
        let empty = !s.base.is_empty() && tip.as_deref() == Some(s.base.as_str());
        let lost = match &tip {
            Some(_) if !empty => only_on(&repo.runner, &s.clean, &[&s.reference()])?,
            _ => Vec::new(),
        };
        if lost.is_empty() && tip.is_some() {
            // First, and allowed to fail. A clean line checked out in another worktree stays, and
            // so does the review, rather than claiming both.
            repo.git(["branch", "-D", short(&s.clean)]).out()?;
        }
        repo.forget(&s)?;
        if !lost.is_empty() {
            let plural = if lost.len() == 1 { "" } else { "s" };
            say!(
                "dropped the review of {}. Its clean line, {}, has {} commit{plural} no other branch has, \
                 so it is left alone -- `git branch -D {}` if you want that work gone too.",
                named(&s.working),
                named(&s.clean),
                lost.len(),
                short(&s.clean)
            );
        } else if tip.is_none() {
            say!(
                "dropped the review of {}; its clean line {} was already gone.",
                named(&s.working),
                named(&s.clean)
            );
        } else {
            let why = if empty {
                "nothing had been approved onto it"
            } else {
                "every commit on it is on another branch too"
            };
            say!(
                "dropped the review of {}, and deleted its clean line {}: {why}.",
                named(&s.working),
                named(&s.clean)
            );
            say!("`curate start --from <base>` begins again.");
        }
        return Ok(0);
    }
    Err(Refused(format!("no review of {name}")))
}
