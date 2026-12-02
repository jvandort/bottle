//! `curate update-base`: the review you're in, onto a new base, in place.
//!
//! For a working line rebased where it stands rather than pushed under a new name. The review's
//! base is still the old one, so everything upstream did since shows up as unreviewed. This is
//! the copy `transfer` makes, onto the same branch: the clean line replayed onto the new base, the
//! approvals merged across, and the new base recorded. Everything is worked out before anything
//! changes, and nothing in the old clean line or approvals is lost. Their old tips are in the
//! reflogs of the clean line and of the approvals ref.

use std::collections::BTreeMap;
use std::fs;

use crate::carry::{Tips, carry, guess, names_for, what_carried};
use crate::error::{Refused, Result};
use crate::gitcmd::{Git, Refs, git};
use crate::modes::switch_mode;
use crate::state::{Mode, Repo, Session, abbrev, named, write};
use crate::ui::{interactive, pick_base, uninterrupted};

fn ask(repo: &Repo, session: &Session) -> Result<String> {
    let mut tips = Tips::new();
    // Read once, for the question.
    let refs = Refs::new();
    let names = names_for(
        repo,
        &session.base,
        session,
        &session.working,
        &mut tips,
        Some(&refs),
    )?;
    let best = guess(
        &session.working,
        &names,
        &repo.objects,
        &mut tips,
        Some(&refs),
    )?;
    let said = if names.is_empty() {
        "no branch".to_string()
    } else {
        names.join(", ")
    };
    let subject = repo.objects.subject(&session.base);
    let header = vec![
        format!("The review of {}", named(&session.working)),
        format!(
            "  current base  {}  ({said})  {subject}",
            abbrev(&session.base, 8)
        ),
        String::new(),
    ];
    let marks = BTreeMap::from([(session.base.clone(), "current base".to_string())]);
    pick_base(
        &session.working,
        &repo.objects,
        best.as_ref(),
        &header,
        &marks,
        &repo.clean_lines(),
    )
}

pub fn update_base(repo: &Repo, args: &[String]) -> Result<i32> {
    if args.len() > 1 {
        return Err(Refused("usage: curate update-base [<base>]".into()));
    }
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
        ask(repo, &session)?
    } else {
        return Err(Refused("which base? `curate update-base <base>`".into()));
    };
    if base == session.base {
        crate::say!(
            "curate: the base is {} already; nothing to change.",
            abbrev(&base, 8)
        );
        return Ok(0);
    }

    let old_base = session.base.clone();
    let Some(old_clean) = repo.objects.rev(&session.clean) else {
        return Err(Refused(format!("{} does not exist", named(&session.clean))));
    };
    // Writes objects and no refs, so a refusal here leaves nothing behind.
    let carried = carry(repo, &session, &base)?;

    // Every question is answered. From here on, things change, together.
    uninterrupted(|| -> Result<()> {
        let mode = repo.mode();
        if mode == Mode::Read {
            // The approvals parked, out of HEAD's way.
            switch_mode(repo, Mode::Write)?;
        }
        let message = format!("curate update-base: onto {}", abbrev(&base, 8));
        git([
            "update-ref",
            "-m",
            &message,
            &session.clean,
            &carried.tip,
            &old_clean,
        ])?;
        session.base = base.clone();
        write(&session.dir.join("base"), &base)?;
        let index = session.index(Mode::Read);
        let tmp = index.with_extension("rebasing");
        repo.index_of(&carried.approved, &tmp)?;
        // Non-zero is normal.
        Git::new(["update-index", "--refresh", "-q"])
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
        &session,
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
