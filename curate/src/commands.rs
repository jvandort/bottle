//! Reporting on reviews.

use crate::carry::names_for;
use crate::error::Result;
use crate::hooks::{foreign, me};
use crate::state::{Repo, Session, abbrev, named, short, shown};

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
    let names = names_for(repo, &session.base, session, &session.working)?;
    let called = if names.is_empty() {
        String::new()
    } else {
        format!(" ({})", names.join(", "))
    };
    let subject = repo.objects.subject(&session.base);
    Ok(format!("{}{called} {subject}", abbrev(&session.base, 8)))
}

pub fn status(repo: &Repo, args: &[String]) -> Result<i32> {
    let porcelain = args.iter().any(|a| a == "--porcelain");
    let wrong = problems(repo);
    let session = repo.session();
    let consistent = repo.consistent();
    let mode = if consistent {
        shown(&repo.mode()).to_string()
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
                    .expected_head(Some(session), &repo.mode())
                    .unwrap_or_default();
                say!(
                    "\nHEAD is {}, not {}: something moved it out from under the review.\n\
                     The approved set is safe in {}.",
                    named(&repo.head()),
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

pub fn list(repo: &Repo, _args: &[String]) -> Result<i32> {
    let sessions = repo.sessions();
    if sessions.is_empty() {
        say!("no reviews");
        return Ok(0);
    }
    let active = repo.session();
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
