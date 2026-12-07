//! `curate update-base`: the review you're in, onto a new base, in place.
//!
//! For a working line rebased where it stands rather than pushed under a new name. The review's
//! base is still the old one, so everything upstream did since shows up as unreviewed. This is
//! the copy `transfer` makes, onto the same branch: the clean line replayed onto the new base, the
//! approvals merged across, and the new base recorded. Everything is worked out before anything
//! changes, and nothing in the old clean line or approvals is lost. Their old tips are in the
//! reflogs of the clean line and of the approvals ref.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::Write;
use std::process::Stdio;

use crate::args::Args;
use crate::carry::{Tips, carry, guess, names_for, what_carried};
use crate::error::{Refused, Result};
use crate::gitcmd::Refs;
use crate::modes::switch_mode;
use crate::state::{Mode, Repo, Session, abbrev, named, write};
use crate::ui::{interactive, pick_base, uninterrupted};

/// Whether the review's working line was rewritten past its base: the base isn't in its history
/// any more, so everything between the two would read as unreviewed, or as undone.
///
/// Only that much is certain. A rebase onto a base further back still has the old one in its
/// history, and only the review it shows can tell you.
pub fn left_behind(repo: &Repo, session: &Session) -> bool {
    !session.base.is_empty()
        && repo.objects.rev(&session.working).is_some()
        && !repo
            .git([
                "merge-base",
                "--is-ancestor",
                &session.base,
                &session.working,
            ])
            .ok()
}

/// What to say about a review left behind, where there's no asking.
pub fn left_behind_note(session: &Session) -> String {
    format!(
        "{} was rewritten, and its review's base {} isn't in it any more.\n\
         `curate update-base` moves the review onto the base it has now.",
        named(&session.working),
        abbrev(&session.base, 8)
    )
}

/// Before reading a review whose working line was rewritten past its base, which base it has now.
///
/// Asked before anything moves, so cancelling leaves you where you were. None when there's
/// nothing to ask, or no one to ask, in which case it's said instead. The answer is for
/// `onto`, once the review is the one you're in.
pub fn ask_if_left_behind(repo: &Repo, session: &Session) -> Result<Option<String>> {
    if !left_behind(repo, session) {
        return Ok(None);
    }
    if session.fixup_pending() || !interactive() {
        eprintln!("curate: {}", left_behind_note(session));
        return Ok(None);
    }
    let why = format!(
        "{} was rewritten, and the review's base isn't in it any more.",
        named(&session.working)
    );
    let base = ask(repo, session, Some(why))?;
    Ok((base != session.base).then_some(base))
}

fn ask(repo: &Repo, session: &Session, why: Option<String>) -> Result<String> {
    let mut tips = Tips::new();
    // Read once, for the question.
    let refs = Refs::new(&repo.runner);
    let names = names_for(
        repo,
        &session.base,
        session,
        &session.working,
        &mut tips,
        Some(&refs),
    )?;
    let replayed = replayed(repo, session).filter(|(base, _)| *base != session.base);
    let best = match &replayed {
        Some((base, _)) => Some((base.clone(), String::new(), String::new())),
        None => guess(repo, &session.working, &names, &mut tips, Some(&refs))?,
    };
    let said = if names.is_empty() {
        "no branch".to_string()
    } else {
        names.join(", ")
    };
    let subject = repo.objects.subject(&session.base);
    let mut header: Vec<String> = why
        .into_iter()
        .flat_map(|why| [why, String::new()])
        .collect();
    header.extend([
        format!("The review of {}", named(&session.working)),
        format!(
            "  current base  {}  ({said})  {subject}",
            abbrev(&session.base, 8)
        ),
        String::new(),
    ]);
    if let Some((base, n)) = &replayed {
        header.push(format!(
            "Suggested: {}, under the review's {n} commit(s), which were rebased onto it",
            abbrev(base, 8)
        ));
    }
    let marks = BTreeMap::from([(session.base.clone(), "current base".to_string())]);
    pick_base(
        repo,
        &session.working,
        best.as_ref(),
        &header,
        &marks,
        &repo.clean_lines(),
    )
}

pub fn update_base(repo: &Repo, args: &Args) -> Result<i32> {
    let Some(mut session) = repo.session() else {
        return Err(Refused("no review here. `curate list` shows them.".into()));
    };
    if session.fixup_pending() {
        return Err(Refused(
            "a fixup is paused on a conflict. Finish it or abort it first.".into(),
        ));
    }

    let base = if let Some(name) = args.first() {
        repo.objects
            .rev(name)
            .ok_or_else(|| Refused(format!("cannot resolve {name}")))?
    } else if interactive() {
        ask(repo, &session, None)?
    } else {
        return Err(Refused("which base? `curate update-base <base>`".into()));
    };
    // A base the working line doesn't have makes everything it has since read as undone, and has
    // the next read ask for the base all over again.
    if repo.objects.rev(&session.working).is_some()
        && !repo
            .git(["merge-base", "--is-ancestor", &base, &session.working])
            .ok()
    {
        return Err(Refused(format!(
            "{} doesn't have {} in its history. Rebase it onto that first, then update the base.",
            named(&session.working),
            abbrev(&base, 8)
        )));
    }
    if base == session.base {
        crate::say!(
            "curate: the base is {} already; nothing to change.",
            abbrev(&base, 8)
        );
        return Ok(0);
    }

    onto(repo, &mut session, &base)
}

/// The review you're in, onto `base`: its clean line replayed there, its approvals carried, and
/// the base recorded. Every check comes before anything changes.
pub fn onto(repo: &Repo, session: &mut Session, base: &str) -> Result<i32> {
    let base = base.to_string();
    let old_base = session.base.clone();
    let Some(old_clean) = repo.objects.rev(&session.clean) else {
        return Err(Refused(format!("{} does not exist", named(&session.clean))));
    };
    // Writes objects and no refs, so a refusal here leaves nothing behind.
    let carried = carry(repo, session, &base)?;

    // Every question is answered. From here on, things change, together.
    uninterrupted(|| -> Result<()> {
        let mode = repo.mode();
        if mode == Mode::Read {
            // The approvals parked, out of HEAD's way.
            switch_mode(repo, Mode::Write)?;
        }
        let message = format!("curate update-base: onto {}", abbrev(&base, 8));
        repo.git([
            "update-ref",
            "-m",
            &message,
            &session.clean,
            &carried.tip,
            &old_clean,
        ])
        .out()?;
        session.base = base.clone();
        write(&session.dir.join("base"), &base)?;
        let index = session.index(Mode::Read);
        let tmp = index.with_extension("rebasing");
        repo.index_of(&carried.approved, &tmp)?;
        // Non-zero is normal.
        repo.git(["update-index", "--refresh", "-q"])
            .index(&tmp)
            .run();
        fs::rename(&tmp, &index)?;
        session.record(repo, Mode::Write)?;
        if mode == Mode::Read {
            switch_mode(repo, Mode::Read)?;
        }
        Ok(())
    })?;

    let names = names_for(
        repo,
        &base,
        session,
        &session.working,
        &mut Tips::new(),
        None,
    )?;
    let called = if names.is_empty() {
        String::new()
    } else {
        format!(" ({})", names.join(", "))
    };
    crate::say!(
        "curate: the review of {} is on {}{called} now, and its clean line at {}.",
        named(&session.working),
        abbrev(&base, 8),
        abbrev(&carried.tip, 8)
    );
    what_carried(&carried);
    crate::say!(
        "        Wrong base? `curate update-base {}` goes back; the clean line was at {}.",
        abbrev(&old_base, 8),
        abbrev(&old_clean, 8)
    );
    Ok(0)
}

/// How far down the new line to look for the review's commits, beyond their own number: what an
/// agent added on top after rebasing. A guess only, so past this it isn't one.
const ADDED_ON_TOP: usize = 100;

/// Where the review's own commits went, when the working line was rebased: the commit under them
/// on the line now, and how many they are.
///
/// Before the rewrite they were the commits between the base and where the line was, its newest
/// reflog entry that still had the base. A rebase replays each as a new commit with the same
/// diff, which `git patch-id` matches whatever the message says. Once all of them are found
/// walking down the line from its tip, everything under them came from elsewhere, and the first
/// commit there is the base. A squash, a conflict resolved, a commit dropped, or no reflog to go
/// by, and nothing's found.
fn replayed(repo: &Repo, session: &Session) -> Option<(String, usize)> {
    let reflog = repo
        .git(["log", "-g", "--format=%H", &session.working])
        .run();
    let old = reflog
        .text()
        .lines()
        .find(|commit| {
            repo.git(["merge-base", "--is-ancestor", &session.base, commit])
                .ok()
        })?
        .to_string();
    let theirs: HashSet<String> =
        patch_ids(repo, &[&format!("{}..{old}", session.base), "--no-merges"])
            .into_iter()
            .map(|(id, _)| id)
            .collect();
    if theirs.is_empty() {
        return None;
    }
    let limit = format!("--max-count={}", theirs.len() + ADDED_ON_TOP);
    let mut left = theirs.clone();
    for (id, commit) in patch_ids(
        repo,
        &[&session.working, "--first-parent", "--no-merges", &limit],
    ) {
        if left.remove(&id) && left.is_empty() {
            let base = repo.objects.rev(&format!("{commit}^"))?;
            return Some((base, theirs.len()));
        }
    }
    None
}

/// Each commit `log_args` lists, newest first, by the patch id of its diff.
fn patch_ids(repo: &Repo, log_args: &[&str]) -> Vec<(String, String)> {
    let mut args = vec![
        "log",
        "-p",
        "--no-color",
        "--no-ext-diff",
        "--format=commit %H",
    ];
    args.extend(log_args);
    let log = repo.git(&args).run();
    if !log.ok() || log.stdout.is_empty() {
        return Vec::new();
    }
    let mut command = repo.runner.command();
    command
        .args(["patch-id", "--stable"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let Ok(mut child) = command.spawn() else {
        return Vec::new();
    };
    let input = log.stdout;
    let mut stdin = child.stdin.take();
    // Written beside the read, so a large diff can't fill both pipes at once.
    let writer = std::thread::spawn(move || {
        if let Some(stdin) = stdin.as_mut() {
            let _ = stdin.write_all(&input);
        }
    });
    let output = child.wait_with_output();
    let _ = writer.join();
    let Ok(output) = output else {
        return Vec::new();
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let (id, commit) = line.split_once(' ')?;
            Some((id.to_string(), commit.to_string()))
        })
        .collect()
}
