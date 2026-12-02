//! Following the working line's upstream while you read.
//!
//! When a fetch moves the branch the working line tracks, and you're reading, the working line
//! comes along, files and all, so your editor shows what just arrived as unread, without leaving
//! read mode. The `reference-transaction` hook calls this, whoever fetched.
//!
//! Only ever a fast-forward, and only when nothing of yours is in the way. The files move by a
//! two-tree `read-tree -m -u` on an index of the working line's own, which refuses to overwrite a
//! change you made, and then the branch moves, checked against where it was. HEAD and the live
//! index (the clean line and your approvals) aren't touched, nor is a paused fixup. Write mode's
//! parked index was built for the old tip, so it goes, and rebuilds on the next switch.

use std::fs;

use crate::error::Result;
use crate::state::{Mode, Repo, abbrev, named, short};

const ZERO: &str = "0000000000000000000000000000000000000000";

fn say(message: &str) {
    eprintln!("curate: {message}");
}

/// `moved` is the transaction's (old, new, ref) lines.
pub fn follow(repo: &Repo, moved: &[(String, String, String)]) -> Result<()> {
    let Some(session) = repo.session() else {
        return Ok(());
    };
    if repo.mode() != Mode::Read || !repo.consistent() {
        return Ok(());
    }
    let upstream = repo
        .git([
            "rev-parse",
            "--symbolic-full-name",
            &format!("{}@{{upstream}}", short(&session.working)),
        ])
        .run()
        .trimmed();
    let new = moved
        .iter()
        .find(|(_, new, reference)| *reference == upstream && new != ZERO)
        .map(|(_, new, _)| new);
    let tip = repo.objects.rev(&session.working);
    let (Some(new), Some(tip)) = (new, tip) else {
        return Ok(());
    };
    if upstream.is_empty() || *new == tip {
        return Ok(());
    }
    if !repo.git(["merge-base", "--is-ancestor", &tip, new]).ok() {
        say(&format!(
            "{} moved, but {} has commits it doesn't, so it stayed where it was. `curate git pull` merges them.",
            short(&upstream),
            named(&session.working)
        ));
        return Ok(());
    }
    let scratch = repo.state.join("upstream.index");
    let files = (|| -> Result<_> {
        repo.index_of(&tip, &scratch)?;
        repo.git(["update-index", "--refresh", "-q"])
            .index(&scratch)
            .run();
        Ok(repo
            .git(["read-tree", "-m", "-u", &tip, new])
            .index(&scratch)
            .run())
    })();
    let _ = fs::remove_file(&scratch);
    let files = files?;
    if !files.ok() {
        let why = files
            .stderr
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("read-tree refused");
        say(&format!(
            "{} moved, but {} stayed where it was: {why}",
            short(&upstream),
            named(&session.working)
        ));
        return Ok(());
    }
    if !repo.git(["update-ref", &session.working, new, &tip]).ok() {
        // The files moved and the branch didn't: something else moved it meanwhile.
        say(&format!(
            "{} moved under curate while it followed {}; your files are at {}. `curate status` says where things stand.",
            named(&session.working),
            short(&upstream),
            abbrev(new, 8)
        ));
        return Ok(());
    }
    let _ = fs::remove_file(session.index(Mode::Write));
    say(&format!(
        "{} followed {} to {}, files and all; what's new is unread.",
        named(&session.working),
        short(&upstream),
        abbrev(new, 8)
    ));
    Ok(())
}
