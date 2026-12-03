//! Choosing a branch to review, and getting onto it.
//!
//! `start` and `transfer` both ask which branch, out of everything local and everything just
//! fetched, and both end up switching to one that may only exist on a remote so far. Everything
//! here but `switch_to` writes nothing, so a question cancelled part way leaves the repository as
//! it was.

use std::collections::{BTreeSet, HashMap};
use std::io::Write;

use crate::error::{Refused, Result};
use crate::gitcmd::Refs;
use crate::pick::Row;
use crate::state::{Repo, named, short};
use crate::timing;

/// The remote a local branch tracks, or None. "." is a local upstream.
pub fn remote_of(repo: &Repo, branch: &str, refs: Option<&Refs>) -> Option<String> {
    let upstream = refs
        .map(|refs| refs.full(&format!("{}@{{upstream}}", short(branch))))
        .unwrap_or_default();
    if let Some(rest) = upstream.strip_prefix("refs/remotes/") {
        return remotes(repo)
            .iter()
            .find(|r| rest.starts_with(&format!("{r}/")))
            .cloned();
    }
    let found = repo
        .git(["config", &format!("branch.{}.remote", short(branch))])
        .out_anyway();
    (!found.is_empty() && found != ".").then_some(found)
}

/// The remotes, longest first, so `bottle/rebase` is found before a remote called `bottle`.
/// Asked once a command, since nothing curate does adds or removes a remote.
pub fn remotes(repo: &Repo) -> &[String] {
    repo.remotes.get_or_init(|| {
        let mut remotes: Vec<String> = repo
            .git(["remote"])
            .out_anyway()
            .split_whitespace()
            .map(String::from)
            .collect();
        // A stable sort, so remotes of one length keep git's order and the choice between them
        // doesn't change from one command to the next.
        remotes.sort_by_key(|r| std::cmp::Reverse(r.len()));
        remotes
    })
}

/// Fetch every remote, or `which`, with git's progress on the terminal.
pub fn fetch(repo: &Repo, which: Option<&[String]>) {
    let mut args = vec!["fetch".to_string()];
    match which {
        None => args.push("--all".into()),
        Some(which) => {
            args.push("--multiple".into());
            args.extend(which.iter().cloned());
        }
    }
    let _ = std::io::stdout().flush();
    let argv = std::iter::once("git".to_string())
        .chain(args.iter().cloned())
        .collect();
    let ok = timing::timed(argv, || {
        let mut command = repo.runner.command();
        command.args(&args);
        command.status().is_ok_and(|status| status.success())
    });
    if !ok {
        // Offline is no reason not to use what's already here.
        eprintln!(
            "curate: `git {}` failed; carrying on with what was already fetched.",
            args.join(" ")
        );
    }
}

/// A ref as the branch it is, without refs/heads/ or the remote's name. `known` is `remotes(repo)`.
pub fn branch_name(reference: &str, known: &[String]) -> String {
    if let Some(name) = reference.strip_prefix("refs/heads/") {
        return name.into();
    }
    let rest = reference.strip_prefix("refs/remotes/").unwrap_or(reference);
    match known.iter().find(|r| rest.starts_with(&format!("{r}/"))) {
        Some(remote) => rest[remote.len() + 1..].into(),
        None => rest.into(),
    }
}

/// The branches under `prefixes`, newest first, as rows to choose from.
pub fn branches(repo: &Repo, prefixes: &[&str], skip: &[String]) -> Vec<Row> {
    let mut args = vec![
        "for-each-ref",
        "--sort=-committerdate",
        "--format=%(symref)%1f%(refname)%1f%(refname:short)%1f%(committerdate:relative)%1f%(subject)",
    ];
    args.extend(prefixes);
    // Unstripped, since trimming would eat an empty field at either end.
    let out = repo.git(&args).run().text();
    let mut rows = Vec::new();
    for line in out.lines() {
        let fields: Vec<&str> = line.split('\x1f').collect();
        let [symref, reference, name, when, subject] = fields[..] else {
            continue;
        };
        if !symref.is_empty() || skip.iter().any(|s| s == reference) {
            continue;
        }
        rows.push(Row::new(
            vec![name.into(), when.into(), subject.into()],
            Some(reference.into()),
        ));
    }
    rows
}

/// Each local branch's upstream, as a full ref ("" for none): one git for every branch, as a
/// listing of hundreds wants.
fn upstreams(repo: &Repo) -> HashMap<String, String> {
    let out = repo
        .git([
            "for-each-ref",
            "--format=%(refname)%1f%(upstream)",
            "refs/heads/",
        ])
        .run()
        .text();
    out.lines()
        .filter_map(|line| line.split_once('\x1f'))
        .map(|(reference, upstream)| (reference.to_string(), upstream.to_string()))
        .collect()
}

fn git_ok(repo: &Repo, args: &[&str]) -> bool {
    repo.git(args).ok()
}

/// Whether `local`, whose upstream is `upstream`, is the branch `reference` is, a remote branch
/// of the same name. It tracks it, or, tracking no remote's, one has the other's commits. A local
/// branch tracking another remote's branch of that name is another branch, whose name only
/// matches.
fn same_branch(repo: &Repo, local: &str, reference: &str, upstream: &str) -> bool {
    if upstream.starts_with("refs/remotes/") {
        return upstream == reference;
    }
    git_ok(repo, &["merge-base", "--is-ancestor", local, reference])
        || git_ok(repo, &["merge-base", "--is-ancestor", reference, local])
}

/// Every branch there is to review, newest first, as rows to choose from.
///
/// Local and remote together, because which one has the work is exactly what you don't want to
/// have to know. A remote branch you already have locally is the local one, so it's listed once.
/// The clean lines aren't work to review, and aren't listed at all. A remote branch whose name a
/// local branch has, but is another branch, is listed with the name it's read as here
/// (`local_for`). Hidden, it would be work there's no way to see.
pub fn to_review(repo: &Repo) -> Vec<Row> {
    let skip = repo.clean_lines();
    let rows = branches(repo, &["refs/heads/", "refs/remotes/"], &skip);
    let known = remotes(repo);
    let tracked = upstreams(repo);
    let local: BTreeSet<String> = rows
        .iter()
        .filter_map(|r| r.value.as_deref())
        .filter(|v| v.starts_with("refs/heads/"))
        .map(|v| branch_name(v, known))
        .collect();
    // A clean line pushed somewhere is still a clean line.
    let clean: BTreeSet<String> = skip.iter().map(|c| branch_name(c, known)).collect();
    let reviewed: BTreeSet<String> = repo.sessions().into_iter().map(|s| s.working).collect();
    let head = repo.head();
    let mut kept = Vec::new();
    for mut row in rows {
        let value = row.value.clone().unwrap_or_default();
        if value.starts_with("refs/remotes/") {
            let name = branch_name(&value, known);
            if clean.contains(&name) {
                continue;
            }
            if local.contains(&name) {
                let mine = format!("refs/heads/{name}");
                if same_branch(
                    repo,
                    &mine,
                    &value,
                    tracked.get(&mine).map_or("", String::as_str),
                ) {
                    continue;
                }
                let aside = format!(
                    "refs/heads/{name}@{}",
                    remote_in(&value, known).unwrap_or_default()
                );
                if tracked.get(&aside) == Some(&value) {
                    continue;
                }
                row.tag = format!("as {}", short(&aside));
                kept.push(row);
                continue;
            }
        }
        if head.as_ref() == Some(&value) {
            row.tag = "current".into();
        } else if reviewed.contains(&value) {
            row.tag = "has a review".into();
        }
        kept.push(row);
    }
    kept
}

/// The local branch for a chosen ref, and the commit it should be at. `again`, if there is one,
/// is the command that takes the branch, to run once a refusal is sorted out.
///
/// Makes nothing. What it says is only done once every question is answered.
pub fn local_for(repo: &Repo, reference: &str, again: Option<&str>) -> Result<(String, String)> {
    if reference.starts_with("refs/heads/") {
        return Ok((reference.into(), reference.into()));
    }
    let local = local_name(repo, reference)?;
    let mine = repo.objects.rev(&local);
    if mine.is_none() || git_ok(repo, &["merge-base", "--is-ancestor", &local, reference]) {
        // Created, or fast-forwarded.
        return Ok((local, reference.into()));
    }
    if git_ok(repo, &["merge-base", "--is-ancestor", reference, &local]) {
        // Yours is ahead: keep it.
        return Ok((local.clone(), local));
    }
    // The merge, not the local branch's name: given that, curate would take the branch as it is
    // and leave what the remote has out.
    let then = again
        .map(|again| format!(", then run `{again} {}` again", short(reference)))
        .unwrap_or_default();
    Err(Refused(format!(
        "{} and {} have diverged, so each has commits the other doesn't. Merge them first with \
         `git switch {} && git merge {}`{then}.",
        named(&local),
        named(reference),
        short(&local),
        short(reference)
    )))
}

/// The local branch a branch's review is read on: itself if it's local, else the remote branch's
/// name, or that with `@<remote>` after it when another remote's branch of that name has it here.
/// Only the name: whether the local one can be moved to it is `local_for`'s to say.
pub fn local_name(repo: &Repo, reference: &str) -> Result<String> {
    if reference.starts_with("refs/heads/") {
        return Ok(reference.into());
    }
    let known = remotes(repo);
    let Some(remote) = remote_in(reference, known) else {
        return Err(Refused(format!("{reference} is not on any remote")));
    };
    let mut local = format!("refs/heads/{}", branch_name(reference, known));
    let tracked = upstreams(repo);
    if elsewhere(&local, reference, &tracked) {
        // Another remote's branch of that name has it here, so this one is read as its name with
        // `@<remote>` after it: the name left as it is, so nothing about how branches are named
        // need be assumed.
        local = format!("{local}@{remote}");
        if elsewhere(&local, reference, &tracked) {
            return Err(Refused(format!(
                "{} here is {}, not {}. Rename it, then read {} again.",
                named(&local),
                named(&tracked[&local]),
                named(reference),
                named(reference)
            )));
        }
    }
    Ok(local)
}

/// The remote a remote branch is on: the longest name that fits.
pub fn remote_in(reference: &str, known: &[String]) -> Option<String> {
    let rest = reference.strip_prefix("refs/remotes/").unwrap_or(reference);
    known
        .iter()
        .find(|r| rest.starts_with(&format!("{r}/")))
        .cloned()
}

/// Whether the local branch `local` is there, tracking another remote branch than `reference`.
fn elsewhere(local: &str, reference: &str, tracked: &HashMap<String, String>) -> bool {
    let upstream = tracked.get(local).map_or("", String::as_str);
    upstream.starts_with("refs/remotes/") && upstream != reference
}

/// Make `chosen`, a remote branch, the upstream of `local`.
///
/// By hand rather than `git branch --track`, which refuses outright when one remote's name is
/// inside another's (`bottle` and `bottle/rebase` both map refs/remotes/bottle/rebase/*), calling
/// it ambiguous. Which remote it is gets decided the way `branch_name` decides it: the longest
/// that matches.
fn track(repo: &Repo, local: &str, chosen: &str) -> Result<()> {
    let Some(rest) = chosen.strip_prefix("refs/remotes/") else {
        return Ok(());
    };
    let Some(remote) = remotes(repo)
        .iter()
        .find(|r| rest.starts_with(&format!("{r}/")))
    else {
        return Ok(());
    };
    let name = short(local);
    repo.git(["config", &format!("branch.{name}.remote"), remote])
        .out()?;
    repo.git([
        "config",
        &format!("branch.{name}.merge"),
        &format!("refs/heads/{}", &rest[remote.len() + 1..]),
    ])
    .out()?;
    Ok(())
}

/// Make `local` what `local_for` said, and check it out.
///
/// Refused if git won't switch, with the branch put back as it was: made if it wasn't there,
/// moved back if it was fast-forwarded.
pub fn switch_to(repo: &Repo, local: &str, chosen: &str, tip: &str) -> Result<()> {
    let before = repo.objects.rev(local);
    match &before {
        None => {
            repo.git(["branch", "--no-track", short(local), chosen])
                .out()?;
            track(repo, local, chosen)?;
        }
        // A fast-forward, checked by local_for.
        Some(_) if tip != local => {
            repo.git(["update-ref", local, tip]).out()?;
        }
        Some(_) => {}
    }
    let switched = repo.git(["switch", short(local)]).run();
    if switched.ok() {
        return Ok(());
    }
    match &before {
        None => {
            repo.git(["branch", "-D", short(local)]).out()?;
        }
        Some(before) if tip != local => {
            repo.git(["update-ref", local, before]).out()?;
        }
        Some(_) => {}
    }
    Err(Refused(format!(
        "git switch {} failed: {}",
        short(local),
        switched.stderr.trim()
    )))
}
