//! `curate integrate`: a pull request without the pull request.
//!
//! What ships is the clean line if you curated one, and the working line if the history came from
//! elsewhere, such as someone else's squash, or your own. It ships only when everything is
//! reviewed and committed, since an uncommitted change is one whoever writes the working line
//! hasn't seen. Commits by others are adopted, rewritten as yours, or kept as theirs, a decision
//! made per person. A commit is yours only when you both wrote it and committed it, so one with you
//! as author that someone else committed, as their rebase leaves it, is theirs to decide on too.
//! They may have folded their own changes into it. The destination is a new branch, or one that can be fast-forwarded, and never
//! anything else, but for one that has moved on since the review's base. With your say-so, the
//! commits are replayed onto it, as a rebase would, and it's fast-forwarded to them. Your
//! approvals hold, since each commit changes what it did, but the combination is untested, which
//! it says. A conflict changes nothing.
//!
//! Every question comes before anything changes. Then the commits are rewritten in the object
//! database, the destination moved and switched to (your files already match it, so nothing on
//! disk moves, unless it was replayed onto), and the review is over: dropped, and both its lines
//! deleted. Their old tips are printed, so nothing is out of reach.
//!
//! Then each branch whose review it ended is deleted from its upstream, where the remote says to:
//! `remote.<name>.curateDelete`. That's done with there too, and whatever keeps it can refuse the
//! delete. It's pushed once the integrate has happened, so a refusal is only reported.

use std::collections::{BTreeSet, HashMap};
use std::io::Write;

use crate::args::Args;
use crate::base::{ask_if_left_behind, left_behind, left_behind_note, onto};
use crate::carry::{MAINLINES, names_for};
use crate::error::{Refused, Result};
use crate::gitcmd::{commit_tree, merge_tree, metadata};
use crate::modes::switch_mode;
use crate::pick::{Row, choose, choose_many};
use crate::state::{Mode, Repo, Session, abbrev, named, short};
use crate::ui::{interactive, uninterrupted};

#[derive(Clone)]
struct Commit {
    oid: String,
    tree: String,
    parents: Vec<String>,
    /// Whose it is, as `whose` says, or empty if it's yours.
    whose: String,
}

/// The commits `revs` name, oldest first: what `rewrite` needs of each, in one git rather than
/// three a commit.
fn commits_in(repo: &Repo, revs: &[String]) -> Result<Vec<Commit>> {
    let mine = mine(repo)?;
    let mut args = vec![
        "log".to_string(),
        "--no-show-signature".into(),
        "--reverse".into(),
        "--topo-order".into(),
        "--format=%H%x1f%T%x1f%P%x1f%ae%x1f%ce".into(),
    ];
    args.extend(revs.iter().cloned());
    let out = repo.git(&args).out()?;
    Ok(out
        .lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split('\x1f').collect();
            let [oid, tree, parents, author, committer] = fields[..] else {
                return None;
            };
            Some(Commit {
                oid: oid.into(),
                tree: tree.into(),
                parents: parents.split_whitespace().map(String::from).collect(),
                whose: whose(&mine, author, committer).unwrap_or("").into(),
            })
        })
        .collect())
}

/// Someone whose commits aren't yours.
struct Author {
    name: String,
    email: String,
    /// "a1b2c3d4  subject", newest first, said to be only committed by them when you wrote it.
    commits: Vec<String>,
}

impl std::fmt::Display for Author {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{} <{}>", self.name, self.email)
    }
}

fn me(repo: &Repo) -> Result<(String, String)> {
    let ident = repo.git(["var", "GIT_AUTHOR_IDENT"]).out()?;
    let (name, rest) = ident.split_once(" <").unwrap_or((&ident, ""));
    let email = rest.split_once('>').map_or(rest, |(email, _)| email);
    Ok((name.into(), email.into()))
}

/// Your emails, as author and as committer. They're usually the same one.
fn mine(repo: &Repo) -> Result<BTreeSet<String>> {
    let committer = repo.git(["var", "GIT_COMMITTER_IDENT"]).out()?;
    let committer = committer
        .split_once(" <")
        .and_then(|(_, rest)| rest.split_once('>'))
        .map_or("", |(email, _)| email);
    Ok(BTreeSet::from([me(repo)?.1, committer.into()]))
}

/// Whose a commit is, by email, if it isn't yours: its author's, or if you wrote it, its
/// committer's.
fn whose<'a>(mine: &BTreeSet<String>, author: &'a str, committer: &'a str) -> Option<&'a str> {
    if !mine.contains(author) {
        Some(author)
    } else if !mine.contains(committer) {
        Some(committer)
    } else {
        None
    }
}

/// Your files as a tree, untracked ones included, whatever the mode.
fn files_tree(repo: &Repo, session: &Session) -> Result<String> {
    let dir = std::env::temp_dir().join(format!("curate-{}-files", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let index = dir.join("index");
    let tree = (|| -> Result<String> {
        repo.index_of(&session.working, &index)?;
        let top = repo.git(["rev-parse", "--show-toplevel"]).out()?;
        repo.git(["-C", &top, "add", "-A"]).index(&index).out()?;
        repo.git(["write-tree"]).index(&index).out()
    })();
    let _ = std::fs::remove_dir_all(&dir);
    tree
}

fn changed(repo: &Repo, a: &str, b: &str) -> Result<Vec<String>> {
    Ok(repo
        .git(["diff", "--name-only", "--no-renames", a, b])
        .out()?
        .lines()
        .map(String::from)
        .collect())
}

fn listed(paths: &[String], most: usize) -> String {
    let shown: Vec<String> = paths.iter().take(most).map(|p| format!("  {p}")).collect();
    let more = if paths.len() > most {
        format!("\n  ... and {} more", paths.len() - most)
    } else {
        String::new()
    };
    shown.join("\n") + &more
}

// -- what ships

/// The clean line if you curated one, the working line otherwise. Refused unless everything is
/// reviewed, and committed on the working line.
/// A review whose working line was rewritten past its base, moved onto the base it has now, as
/// reading it does. What it ships is then what it changes from that base, and anything that
/// leaves unreviewed is refused as ever. Off a terminal there's no one to ask, so it's refused.
fn on_its_base(repo: &Repo, mut session: Session) -> Result<Session> {
    if !left_behind(repo, &session) {
        return Ok(session);
    }
    if !interactive() {
        return Err(Refused(left_behind_note(&session)));
    }
    let Some(base) = ask_if_left_behind(repo, &session)? else {
        return Err(Refused(format!(
            "the review's base {} still isn't in {}, so there's nothing to say what it changes.",
            abbrev(&session.base, 8),
            named(&session.working)
        )));
    };
    onto(repo, &mut session, &base)?;
    repo.session()
        .ok_or_else(|| Refused("the review is gone. `curate list` shows them.".into()))
}

fn line_to_ship(repo: &Repo, session: &Session) -> Result<String> {
    let (Some(working), Some(clean)) = (
        repo.objects.rev(&session.working),
        repo.objects.rev(&session.clean),
    ) else {
        return Err(Refused(
            "a line of this review is missing. `curate status` says which.".into(),
        ));
    };
    let files = files_tree(repo, session)?;
    let uncommitted = changed(repo, &format!("{working}^{{tree}}"), &files)?;
    if !uncommitted.is_empty() {
        return Err(Refused(format!(
            "your files have changes not committed on {}:\n{}\nWhoever writes the working line has \
             not seen them. Commit them there, or hand them back, before integrating.",
            named(&session.working),
            listed(&uncommitted, 10)
        )));
    }
    let unreviewed = match session.approved_tree(repo, repo.mode()) {
        Some(approved) => changed(repo, &approved, &files)?,
        None => Vec::new(),
    };
    if !unreviewed.is_empty() {
        return Err(Refused(format!(
            "{} file(s) still unreviewed:\n{}\n`curate read` and finish first.",
            unreviewed.len(),
            listed(&unreviewed, 10)
        )));
    }
    if clean != session.base {
        if repo.objects.tree(&clean) != repo.objects.tree(&working) {
            return Err(Refused(format!(
                "the clean line {} has commits on it, but not all of what you approved. Commit the rest there first.",
                named(&session.clean)
            )));
        }
        return Ok(clean);
    }
    if working == session.base {
        return Err(Refused(
            "there is nothing to integrate: the working line is at the base".into(),
        ));
    }
    Ok(working)
}

// -- whose commits

/// Whose the commits `revs` name are, besides yours, newest first. A commit you wrote is still
/// someone else's when they committed it.
fn others(repo: &Repo, revs: &[String]) -> Result<Vec<Author>> {
    let mine = mine(repo)?;
    let mut found: Vec<Author> = Vec::new();
    let mut args = vec![
        "log".to_string(),
        "--no-show-signature".into(),
        "--format=%H%x1f%an%x1f%ae%x1f%cn%x1f%ce%x1f%s".into(),
    ];
    args.extend(revs.iter().cloned());
    for line in repo.git(&args).out()?.lines() {
        let fields: Vec<&str> = line.splitn(6, '\x1f').collect();
        let [c, author_name, author, committer_name, committer, subject] = fields[..] else {
            continue;
        };
        let Some(email) = whose(&mine, author, committer) else {
            continue;
        };
        let (name, only_committed) = if email == author {
            (author_name, false)
        } else {
            (committer_name, true)
        };
        let at = match found.iter().position(|a| a.email == email) {
            Some(at) => at,
            None => {
                found.push(Author {
                    name: name.into(),
                    email: email.into(),
                    commits: Vec::new(),
                });
                found.len() - 1
            }
        };
        let how = if only_committed {
            "  (you wrote it, they committed it)"
        } else {
            ""
        };
        found[at]
            .commits
            .push(format!("{}  {subject}{how}", abbrev(c, 8)));
    }
    Ok(found)
}

/// The commits, so you can see whether there's a squash to ask for before deciding anything.
/// Under each author's name when there are several.
fn which(authors: &[Author], most: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for a in authors {
        if authors.len() > 1 {
            lines.push(format!("  {a}"));
        }
        let indent = if authors.len() > 1 { "    " } else { "  " };
        lines.extend(a.commits.iter().map(|c| format!("{indent}{c}")));
    }
    if lines.len() > most {
        let more = lines.len() - most + 1;
        lines.truncate(most - 1);
        lines.push(format!("  … and {more} more"));
    }
    lines
}

fn joined(authors: &[&Author]) -> String {
    authors
        .iter()
        .map(|a| a.to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

fn matching<'a>(authors: &'a [Author], said: &str) -> Result<&'a Author> {
    let hits: Vec<&Author> = authors
        .iter()
        .filter(|a| a.name == said || a.email == said)
        .collect();
    match hits[..] {
        [one] => Ok(one),
        [] => Err(Refused(format!(
            "none of these commits is by {said:?}. Their authors: {}",
            joined(&authors.iter().collect::<Vec<_>>())
        ))),
        _ => Err(Refused(format!(
            "{said:?} could be any of {}; use the email",
            joined(&hits)
        ))),
    }
}

/// The emails whose commits become yours. Every other author is decided on, by flags that name
/// each one, or on a terminal, one by one.
fn to_adopt(authors: &[Author], adopt: &[String], keep: &[String]) -> Result<BTreeSet<String>> {
    if authors.is_empty() {
        return Ok(BTreeSet::new());
    }
    if !adopt.is_empty() || !keep.is_empty() {
        let yes: BTreeSet<String> = adopt
            .iter()
            .map(|a| matching(authors, a).map(|a| a.email.clone()))
            .collect::<Result<_>>()?;
        let no: BTreeSet<String> = keep
            .iter()
            .map(|a| matching(authors, a).map(|a| a.email.clone()))
            .collect::<Result<_>>()?;
        if yes.intersection(&no).next().is_some() {
            return Err(Refused("an author cannot be both adopted and not".into()));
        }
        let missing: Vec<&Author> = authors
            .iter()
            .filter(|a| !yes.contains(&a.email) && !no.contains(&a.email))
            .collect();
        if !missing.is_empty() {
            return Err(Refused(format!(
                "every author has to be decided on. Not yet: {}. `--adopt <author>` or `--no-adopt <author>`.",
                joined(&missing)
            )));
        }
        return Ok(yes);
    }
    if !interactive() {
        let counts: Vec<String> = authors
            .iter()
            .map(|a| format!("{a} ({})", a.commits.len()))
            .collect();
        return Err(Refused(format!(
            "these commits are not yours: {}\n{}\nSay for each author: `--adopt <author>` or `--no-adopt <author>`.",
            counts.join(", "),
            which(authors, 12).join("\n")
        )));
    }
    let total: usize = authors.iter().map(|a| a.commits.len()).sum();
    if let [a] = authors {
        let mut header = vec![format!("{total} commit(s) by {a} are not yours:")];
        header.extend(which(authors, 12));
        header.push(String::new());
        let rows = vec![
            Row::new(vec!["Adopt them as yours".into()], Some("adopt".into())),
            Row::new(vec!["Keep them as they are".into()], Some("keep".into())),
        ];
        let answer = choose(&header, rows, 0, None, "cancelled; nothing was changed")?;
        return Ok(if answer == "adopt" {
            BTreeSet::from([a.email.clone()])
        } else {
            BTreeSet::new()
        });
    }
    let rows: Vec<Row> = authors
        .iter()
        .map(|a| {
            Row::new(
                vec![a.to_string(), format!("{} commit(s)", a.commits.len())],
                Some(a.email.clone()),
            )
        })
        .collect();
    let mut header = vec![format!("{total} commits are not yours:")];
    header.extend(which(authors, 12));
    header.extend([
        String::new(),
        "Tick the authors to adopt as yours; the rest stay theirs.".into(),
        String::new(),
    ]);
    Ok(
        choose_many(&header, rows, "cancelled; nothing was changed")?
            .into_iter()
            .collect(),
    )
}

// -- where it goes

fn checked_out_elsewhere(repo: &Repo, branch: &str) -> Result<bool> {
    let out = repo.git(["worktree", "list", "--porcelain"]).out()?;
    let wanted = format!("branch {branch}");
    Ok(out.lines().any(|line| line == wanted))
}

/// A branch that `tip` fast-forwards.
fn can_take(repo: &Repo, branch: &str, tip: &str) -> bool {
    repo.git(["merge-base", "--is-ancestor", branch, tip]).ok()
}

/// A branch that has the review's base and has moved on since: one to replay the review onto.
fn moved_on(repo: &Repo, session: &Session, branch: &str) -> bool {
    repo.git(["merge-base", "--is-ancestor", &session.base, branch])
        .ok()
}

struct Destination {
    reference: String,
    /// Moved on since the base: the commits are replayed onto it.
    replay: bool,
    /// Picked from a list that said it replays.
    said_so: bool,
}

/// refs/heads/<name>: an existing branch to fast-forward, or to replay onto, or a new one.
///
/// Never this review's working line, nor any review's clean line, since what's on a clean line is
/// what that review approved, and nothing else puts it there. Another review's working line is
/// fine. Moving one is how its review gets more to read.
fn destination(
    repo: &Repo,
    session: &Session,
    tip: &str,
    into: Option<&str>,
) -> Result<Destination> {
    let mut taken = repo.clean_lines();
    taken.push(session.working.clone());

    let check = |name: &str| -> (Option<String>, String) {
        let reference = format!("refs/heads/{name}");
        if !repo.git(["check-ref-format", "--branch", name]).ok() {
            return (None, format!("{name:?} is not a branch name"));
        }
        if taken.contains(&reference) {
            return (None, format!("{name} belongs to a review"));
        }
        let replay = repo.objects.rev(&reference).is_some() && !can_take(repo, &reference, tip);
        if replay && !moved_on(repo, session, &reference) {
            return (
                None,
                format!(
                    "{name} cannot be fast-forwarded to this, nor replayed onto: it does not have the review's base"
                ),
            );
        }
        match checked_out_elsewhere(repo, &reference) {
            Ok(true) => (None, format!("{name} is checked out in another worktree")),
            Ok(false) => (Some(reference), String::new()),
            Err(error) => (None, error.to_string()),
        }
    };
    let found = |reference: String, said_so: bool| -> Destination {
        let replay = repo.objects.rev(&reference).is_some() && !can_take(repo, &reference, tip);
        Destination {
            reference,
            replay,
            said_so: said_so && replay,
        }
    };

    if let Some(into) = into {
        let (reference, why) = check(into);
        return match reference {
            Some(reference) => Ok(found(reference, false)),
            None => Err(Refused(why)),
        };
    }
    if !interactive() {
        return Err(Refused(
            "into which branch? `--into <branch>`, new or one that fast-forwards or has moved on since the base".into(),
        ));
    }
    // origin's branch is a guess at yours of that name.
    let local = |name: &str| name.strip_prefix("origin/").unwrap_or(name).to_string();
    let guesses: BTreeSet<String> = names_for(
        repo,
        &session.base,
        session,
        &session.working,
        &mut Default::default(),
        None,
    )?
    .iter()
    .map(|n| local(n.split('~').next().unwrap_or("")))
    .collect();
    let mut rows = vec![Row::new(vec!["<new branch…>".into()], None).prompt("new branch: ")];
    let mut replays = BTreeSet::new();
    // --merged: the branches `tip` fast-forwards, all in one call. Asking merge-base about each in
    // turn costs a git per branch you've ever made.
    let merged = repo
        .git([
            "for-each-ref",
            "--sort=-committerdate",
            &format!("--merged={tip}"),
            "--format=%(refname)%1f%(committerdate:relative)%1f%(subject)",
            "refs/heads/",
        ])
        .run()
        .text();
    for line in merged.lines() {
        let fields: Vec<&str> = line.split('\x1f').collect();
        let [reference, when, subject] = fields[..] else {
            continue;
        };
        let name = short(reference);
        if taken.iter().any(|t| t == reference) {
            continue;
        }
        let tag = if guesses.contains(name) {
            "best guess"
        } else {
            ""
        };
        rows.push(
            Row::new(
                vec![name.into(), when.into(), subject.into()],
                Some(reference.into()),
            )
            .tag(tag),
        );
    }
    // Then those moved on since the base, to replay onto.
    let moved = repo
        .git([
            "for-each-ref",
            "--sort=-committerdate",
            &format!("--contains={}", session.base),
            &format!("--no-merged={tip}"),
            "--format=%(refname)%1f%(committerdate:relative)%1f%(subject)",
            "refs/heads/",
        ])
        .run()
        .text();
    for line in moved.lines() {
        let fields: Vec<&str> = line.split('\x1f').collect();
        let [reference, when, subject] = fields[..] else {
            continue;
        };
        let name = short(reference);
        if taken.iter().any(|t| t == reference) || checked_out_elsewhere(repo, reference)? {
            continue;
        }
        let tag = if guesses.contains(name) {
            "replays onto it, best guess"
        } else {
            "replays onto it"
        };
        replays.insert(reference.to_string());
        rows.push(
            Row::new(
                vec![name.into(), when.into(), subject.into()],
                Some(reference.into()),
            )
            .tag(tag),
        );
    }

    // Starting on the best guess: a mainline if it's one, over a branch left where the base is.
    let head = repo
        .git(["rev-parse", "--abbrev-ref", "origin/HEAD"])
        .out_anyway();
    let mainlines: Vec<String> = std::iter::once(head.as_str())
        .chain(MAINLINES)
        .map(local)
        .collect();
    let at = |name: &str| {
        let reference = format!("refs/heads/{name}");
        rows.iter()
            .position(|r| r.value.as_deref() == Some(reference.as_str()))
    };
    let cursor = mainlines
        .iter()
        .filter(|m| guesses.contains(*m))
        .find_map(|m| at(m))
        .or_else(|| guesses.iter().filter_map(|g| at(g)).min())
        .unwrap_or(0);

    let typed = |text: &str| check(text.trim());
    let header = [
        format!("Integrate {} into:", named(&session.working)),
        String::new(),
    ];
    let picked = choose(
        &header,
        rows,
        cursor,
        Some(&typed),
        "cancelled; nothing was changed",
    )?;
    let said_so = replays.contains(&picked);
    Ok(found(picked, said_so))
}

/// Replaying needs your say-so: --replay, a list that said it replays, or a yes.
fn agree_to_replay(repo: &Repo, target: &Destination, base: &str, said: bool) -> Result<()> {
    if said || target.said_so {
        return Ok(());
    }
    let ahead = repo
        .git([
            "rev-list",
            "--count",
            &format!("{base}..{}", target.reference),
        ])
        .out()?;
    let what = format!(
        "{} has moved on by {ahead} commit(s) since this review's base, so it cannot be fast-forwarded to this",
        named(&target.reference)
    );
    if !interactive() {
        return Err(Refused(format!(
            "{what}. `--replay` replays the commits onto it, as a rebase would; the result is untested together."
        )));
    }
    let header = [
        format!("{what}."),
        "Replay the commits onto it, as a rebase would? Your approvals hold; the result is untested together.".into(),
        String::new(),
    ];
    choose(
        &header,
        vec![Row::new(vec!["Replay onto it".into()], Some("yes".into()))],
        0,
        None,
        "cancelled; nothing was changed",
    )?;
    Ok(())
}

// -- doing it

/// Adopted commits as yours, author date kept, and anything above one rebuilt on its new parent.
/// Below the first, nothing changes.
fn rewrite(
    repo: &Repo,
    commits: &[Commit],
    adopt: &BTreeSet<String>,
) -> Result<HashMap<String, String>> {
    let mut new: HashMap<String, String> = HashMap::new();
    for c in commits {
        let mapped: Vec<String> = c
            .parents
            .iter()
            .map(|p| new.get(p).cloned().unwrap_or_else(|| p.clone()))
            .collect();
        let made = if !adopt.contains(&c.whose) && mapped == c.parents {
            c.oid.clone()
        } else {
            remade(repo, c, &c.tree, &mapped, adopt)?
        };
        new.insert(c.oid.clone(), made);
    }
    Ok(new)
}

/// `c` with this tree and these parents: the same message, author, and author date, but you, if
/// adopted. You're its committer either way, as now.
fn remade(
    repo: &Repo,
    c: &Commit,
    tree: &str,
    parents: &[String],
    adopt: &BTreeSet<String>,
) -> Result<String> {
    let (mut env, message) = metadata(&repo.runner, &c.oid)?;
    if adopt.contains(&c.whose) {
        let (name, email) = me(repo)?;
        for (key, value) in env.iter_mut() {
            match key.as_str() {
                "GIT_AUTHOR_NAME" => *value = name.clone(),
                "GIT_AUTHOR_EMAIL" => *value = email.clone(),
                _ => {}
            }
        }
    }
    commit_tree(&repo.runner, tree, parents, &message, &env, true)
}

/// The commits replayed onto `onto`, adopted as `rewrite` would: the new tip, how many there are,
/// and those that had nothing left to do there (on it already), dropped. A merge commit, or a
/// conflict, refuses, and the commits made are only objects, unreferenced.
fn replay(
    repo: &Repo,
    commits: &[Commit],
    onto: &str,
    adopt: &BTreeSet<String>,
) -> Result<(String, usize, Vec<Commit>)> {
    if commits.iter().any(|c| c.parents.len() != 1) {
        return Err(Refused(
            "a merge commit cannot be replayed. Rebase the working line onto the destination yourself, then `curate update-base`.".into(),
        ));
    }
    let mut new: HashMap<String, String> = HashMap::new();
    let mut dropped = Vec::new();
    let mut tip = onto.to_string();
    for c in commits {
        let parent = new
            .get(&c.parents[0])
            .cloned()
            .unwrap_or_else(|| onto.to_string());
        let (tree, conflicts) = merge_tree(&repo.runner, &c.parents[0], &parent, &c.oid)?;
        if let Some(conflicts) = conflicts.filter(|c| !c.is_empty()) {
            let paths: Vec<String> = conflicts.into_keys().collect();
            return Err(Refused(format!(
                "replaying {} conflicts, in:\n{}\nNothing was changed. Rebase the working line onto the \
                 destination yourself, then `curate update-base`.",
                abbrev(&c.oid, 8),
                listed(&paths, 10)
            )));
        }
        if tree
            == repo
                .git(["rev-parse", &format!("{parent}^{{tree}}")])
                .out()?
        {
            new.insert(c.oid.clone(), parent);
            dropped.push(c.clone());
        } else {
            tip = remade(repo, c, &tree, &[parent], adopt)?;
            new.insert(c.oid.clone(), tip.clone());
        }
    }
    Ok((tip, commits.len() - dropped.len(), dropped))
}

/// Drop the review and delete both its lines. What was deleted, and where each one was.
///
/// A line another review still needs is left, and so is `keep`: the branch the work was
/// integrated into, which an earlier version was reviewed on when the copy was stacked on top of
/// it.
fn finish_review(repo: &Repo, session: &Session, keep: &str) -> Result<Vec<String>> {
    let others: BTreeSet<String> = repo
        .sessions()
        .into_iter()
        .filter(|s| s.slug != session.slug)
        .flat_map(|s| [s.clean, s.working])
        .collect();
    let mut gone = Vec::new();
    for reference in [&session.clean, &session.working] {
        if let Some(tip) = repo.objects.rev(reference)
            && !others.contains(reference)
            && reference != keep
        {
            repo.git(["branch", "-D", short(reference)]).out()?;
            gone.push(format!("{} (was {})", named(reference), abbrev(&tip, 8)));
        }
    }
    repo.forget(session)?;
    Ok(gone)
}

/// The reviews this one was copied from, newest first: earlier versions of the same work. The
/// chain ends at one already dropped, by its id, since a review started since on the same branch
/// isn't an earlier one.
fn earlier(repo: &Repo, session: &Session) -> Vec<Session> {
    let mut by_id: HashMap<String, Session> = repo
        .sessions()
        .into_iter()
        .map(|s| (s.id.clone(), s))
        .collect();
    let mut found: Vec<Session> = Vec::new();
    let mut prior = session.copied_from.as_ref().and_then(|id| by_id.remove(id));
    while let Some(p) = prior {
        if p.slug == session.slug || found.iter().any(|s| s.slug == p.slug) {
            break;
        }
        let next = p.copied_from.clone();
        found.push(p);
        prior = next.and_then(|id| by_id.remove(&id));
    }
    found
}

/// (remote, ref) each review's working line tracks, where the remote says curate deletes what it
/// integrates. Read before the reviews go, as their branches' config goes with them.
fn upstreams(repo: &Repo, sessions: &[&Session]) -> Vec<(String, String)> {
    let mut found = Vec::new();
    for s in sessions {
        let name = short(&s.working);
        let remote = repo
            .git(["config", "--get", &format!("branch.{name}.remote")])
            .out_anyway();
        let merge = repo
            .git(["config", "--get", &format!("branch.{name}.merge")])
            .out_anyway();
        if !remote.is_empty()
            && !merge.is_empty()
            && repo
                .git([
                    "config",
                    "--type=bool",
                    "--get",
                    &format!("remote.{remote}.curateDelete"),
                ])
                .out_anyway()
                == "true"
        {
            found.push((remote, merge));
        }
    }
    found
}

/// Push a delete of each. What the remote says comes through, and a refusal is said, not raised.
fn delete_upstreams(repo: &Repo, found: &[(String, String)]) {
    for (remote, reference) in found {
        // Before what git says.
        let _ = std::io::stdout().flush();
        let mut command = repo.runner.command();
        command.args(["push", "-q", remote, &format!(":{reference}")]);
        if command.status().is_ok_and(|s| s.success()) {
            say!("Deleted {} from {remote}.", short(reference));
        } else {
            say!(
                "Kept {} on {remote}: it refused the delete. The integrate stands.",
                short(reference)
            );
        }
    }
}

pub fn integrate(repo: &Repo, args: &Args) -> Result<i32> {
    let into = args.value("--into");
    let adopt: Vec<String> = args
        .values("--adopt")
        .into_iter()
        .map(String::from)
        .collect();
    let keep: Vec<String> = args
        .values("--no-adopt")
        .into_iter()
        .map(String::from)
        .collect();
    let said_replay = args.has("--replay");

    let Some(session) = repo.session() else {
        return Err(Refused(
            "no review here to integrate. `curate list` shows them.".into(),
        ));
    };
    if session.fixup_pending() {
        return Err(Refused(
            "a fixup is paused on a conflict. Finish it or abort it first.".into(),
        ));
    }

    let session = on_its_base(repo, session)?;

    let tip = line_to_ship(repo, &session)?;
    let not_base = format!("^{}", session.base);
    let adopted = to_adopt(
        &others(repo, &[tip.clone(), not_base.clone()])?,
        &adopt,
        &keep,
    )?;
    let chosen = destination(repo, &session, &tip, into.filter(|i| !i.is_empty()))?;
    let target = chosen.reference.clone();
    let old_target = repo.objects.rev(&target);
    if chosen.replay {
        agree_to_replay(repo, &chosen, &session.base, said_replay)?;
    }
    // What a branch being fast-forwarded already has stays exactly as it is.
    let mut revs = vec![tip.clone(), not_base];
    if old_target.is_some() {
        revs.push(format!("^{target}"));
    }
    let commits = commits_in(repo, &revs)?;
    let mut dropped: Vec<Commit> = Vec::new();
    let mut count = commits.len();
    let mut replayed_tip = None;
    if chosen.replay
        && let Some(old) = &old_target
    {
        // Every question is answered. A conflict refuses here, having made only objects.
        let (new_tip, n, gone) = replay(repo, &commits, old, &adopted)?;
        replayed_tip = Some(new_tip);
        count = n;
        dropped = gone;
    }

    // From here on, things change, and stopping half way would leave a destination moved and a
    // review that refuses to integrate again, so nothing stops it.
    let (upstream, gone, ended) = uninterrupted(|| -> Result<_> {
        let new_tip = match replayed_tip {
            Some(new_tip) => new_tip,
            None if commits.is_empty() => tip.clone(),
            None => rewrite(repo, &commits, &adopted)?
                .get(&tip)
                .cloned()
                .unwrap_or_else(|| tip.clone()),
        };
        if repo.mode() == Mode::Read {
            switch_mode(repo, Mode::Write)?;
        }
        if chosen.replay {
            // Your files are the shipped line's. They become the destination's, with what it has
            // since.
            repo.git(["read-tree", "-m", "-u", &tip, &new_tip]).out()?;
        }
        let mut update = vec![
            "update-ref".to_string(),
            "-m".into(),
            "curate integrate".into(),
            target.clone(),
            new_tip,
        ];
        update.extend(old_target.clone());
        repo.git(&update).out()?;
        // Not a checkout: your files already match the destination, so this is HEAD and the
        // index, as a mode switch is. The reflog says what the `git switch` this replaces said.
        let message = format!(
            "checkout: moving from {} to {}",
            short(&session.working),
            short(&target)
        );
        repo.git(["symbolic-ref", "-m", &message, "HEAD", &target])
            .out()?;
        repo.git(["reset", "-q"]).out()?;
        // Read before the review goes, since what it was copied from is in its state.
        let priors = earlier(repo, &session);
        let mut all = vec![&session];
        all.extend(priors.iter());
        let upstream = upstreams(repo, &all);
        let gone = finish_review(repo, &session, &target)?;
        let mut ended = Vec::new();
        for prior in &priors {
            ended.push((prior.working.clone(), finish_review(repo, prior, &target)?));
        }
        Ok((upstream, gone, ended))
    })?;

    let how = match &old_target {
        Some(old) if chosen.replay => format!("replayed onto it at {}", abbrev(old, 8)),
        Some(old) => format!("fast-forwarded from {}", abbrev(old, 8)),
        None => "a new branch".into(),
    };
    say!(
        "curate: integrated {count} commit(s) into {}, {how}.",
        named(&target)
    );
    if !adopted.is_empty() {
        let mine = commits
            .iter()
            .filter(|c| adopted.contains(&c.whose) && !dropped.iter().any(|d| d.oid == c.oid))
            .count();
        say!("        adopted {mine} of them as yours.");
    }
    if !dropped.is_empty() {
        let oids: Vec<&str> = dropped.iter().map(|c| abbrev(&c.oid, 8)).collect();
        say!(
            "        {} more had nothing left to do there, so were dropped: {}.",
            dropped.len(),
            oids.join(", ")
        );
    }
    if chosen.replay {
        say!("        what it makes together is untested: run your tests.");
    }
    if !gone.is_empty() {
        say!(
            "        the review is over; deleted {}.",
            gone.join(", and ")
        );
    }
    for (working, deleted) in ended {
        let what = if deleted.is_empty() {
            String::new()
        } else {
            format!("; deleted {}", deleted.join(", and "))
        };
        say!(
            "        so is the review of {} it was copied from{what}.",
            named(&working)
        );
    }
    delete_upstreams(repo, &upstream);
    Ok(0)
}
