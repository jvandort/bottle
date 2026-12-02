//! Copying a review onto another working line: the clean line and the approvals.
//!
//! Whoever writes the working line may push a rebase as a new branch rather than force-push it,
//! and the review belongs with the new one. It's copied, never moved. The review it came from is
//! left exactly as it was, so a copy that goes wrong costs a `drop`.
//!
//! On the same base that's two refs: the clean line's tip and the approved tree are taken as
//! they are, and whatever the rebase changed shows up as unreviewed. On a new base the clean line
//! is replayed onto it, entirely in the object database, and the approvals merged across. Nothing
//! here ever stops on a conflict. A clean commit that conflicts ends the replay, and it and every
//! commit after it fall back to approved-but-uncommitted. An approval that conflicts falls back
//! to unreviewed. Both are still in the old review, so falling back loses nothing.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::error::{Refused, Result};
use crate::gitcmd::{Refs, commit_tree, merge_tree, metadata};
use crate::state::{Mode, Repo, Session, abbrev, named, short};
use crate::ui::{default_base, interactive, pick_base};

/// Where a base is usually found, in the order a person would name it.
pub const MAINLINES: [&str; 5] = [
    "origin/HEAD",
    "origin/main",
    "origin/master",
    "main",
    "master",
];

/// Mainlines' tips, resolved once for whatever asks.
pub type Tips = HashMap<String, Option<String>>;

pub struct Carried {
    /// The new clean line.
    pub tip: String,
    /// The approved tree, on top of it.
    pub approved: String,
    /// Subjects replayed.
    pub replayed: Vec<String>,
    /// Subjects already in the base.
    pub upstream: Vec<String>,
    /// Subjects where the replay stopped, and after.
    pub uncommitted: Vec<String>,
    /// Paths whose approval didn't carry.
    pub unreviewed: Vec<String>,
}

impl Carried {
    pub fn new(tip: String, approved: String) -> Carried {
        Carried {
            tip,
            approved,
            replayed: Vec::new(),
            upstream: Vec::new(),
            uncommitted: Vec::new(),
            unreviewed: Vec::new(),
        }
    }
}

pub fn find(repo: &Repo, name: &str) -> Result<Session> {
    for s in repo.sessions() {
        if [
            short(&s.clean),
            s.clean.as_str(),
            short(&s.working),
            s.working.as_str(),
        ]
        .contains(&name)
        {
            if s.fixup_pending() {
                return Err(Refused(format!(
                    "the review of {} has a fixup paused on a conflict. Finish it or abort it before copying the review.",
                    named(&s.working)
                )));
            }
            return Ok(s);
        }
    }
    Err(Refused(format!(
        "no review of {name} to copy. `curate list` shows them."
    )))
}

// -- the base

/// Refs that would name the old base by the branches under review. True, and no help in finding
/// the line it came from.
pub fn excluded(repo: &Repo, source: &Session, head: &str, refs: Option<&Refs>) -> Vec<String> {
    let mut skip = repo.clean_lines();
    skip.push("refs/curate/*".into());
    for line in [source.working.as_str(), head] {
        skip.push(line.into());
        let name = format!("{}@{{upstream}}", short(line));
        let up = match refs {
            Some(refs) => refs.full(&name),
            None => repo
                .git(["rev-parse", "--symbolic-full-name", &name])
                .out_anyway(),
        };
        if up.starts_with("refs/") {
            skip.push(up);
        }
    }
    skip
}

fn glob(pattern: &str, reference: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(prefix) => reference.starts_with(prefix),
        None => reference == pattern,
    }
}

fn abbrev_ref(repo: &Repo, name: &str, refs: Option<&Refs>) -> Result<String> {
    match refs {
        Some(refs) => Ok(refs.abbrev(name)),
        None => repo.git(["rev-parse", "--abbrev-ref", name]).out(),
    }
}

fn tip_of(repo: &Repo, tips: &mut Tips, line: &str) -> Option<String> {
    tips.entry(line.to_string())
        .or_insert_with(|| repo.objects.rev(line))
        .clone()
}

/// What a person would call this commit: the branches on it, and where it is on a mainline.
/// Failing both, whatever name-rev finds.
pub fn names_for(
    repo: &Repo,
    commit: &str,
    source: &Session,
    head: &str,
    tips: &mut Tips,
    refs: Option<&Refs>,
) -> Result<Vec<String>> {
    let skip = excluded(repo, source, head, refs);
    // %(refname:short) is what `rev-parse --abbrev-ref` says, without a git a ref. With a remote,
    // a mainline commit has dozens on it.
    let on = repo
        .git([
            "for-each-ref",
            "--points-at",
            commit,
            "--format=%(refname)%1f%(refname:short)",
            "refs/heads",
            "refs/remotes",
            "refs/tags",
        ])
        .out()?;
    let mut names: Vec<String> = on
        .lines()
        .filter_map(|line| {
            let (reference, name) = line.split_once('\x1f').unwrap_or((line, ""));
            let skipped = skip.iter().any(|p| glob(p, reference)) || reference.ends_with("/HEAD");
            (!skipped).then(|| name.to_string())
        })
        .collect();
    for line in MAINLINES {
        let Some(tip) = tip_of(repo, tips, line) else {
            continue;
        };
        if repo.git(["merge-base", "--is-ancestor", commit, &tip]).ok() {
            let name = abbrev_ref(repo, line, refs)?;
            if !names.contains(&name) {
                let ahead = repo
                    .git(["rev-list", "--count", &format!("{commit}..{tip}")])
                    .out()?;
                names.push(format!("{name}~{ahead}"));
            }
            break;
        }
    }
    if !names.is_empty() {
        return Ok(names);
    }
    let mut args = vec!["name-rev".to_string(), "--name-only".into()];
    args.extend(skip.iter().map(|p| format!("--exclude={p}")));
    args.push(commit.into());
    let found = repo.git(&args).out_anyway();
    Ok(match found.as_str() {
        "" | "undefined" => Vec::new(),
        _ => vec![found.strip_prefix("remotes/").unwrap_or(&found).to_string()],
    })
}

/// Where the new line left the line the old base came from: (base, the line, its tip).
///
/// Every candidate is a line the new one might have been rebased onto: the old base's branches,
/// their upstreams (the new line was rebased onto origin/main, while your main may not have moved
/// since), and the usual mainlines. The guess is the merge base nearest the new line's tip, so a
/// stale branch still sitting on the old base can't hide a rebase.
pub fn guess(
    repo: &Repo,
    head: &str,
    names: &[String],
    tips: &mut Tips,
    refs: Option<&Refs>,
) -> Result<Option<(String, String, String)>> {
    let mut candidates: Vec<String> = Vec::new();
    for name in names {
        let branch = name
            .split('~')
            .next()
            .unwrap_or("")
            .split('^')
            .next()
            .unwrap_or("");
        let upstream = format!("{branch}@{{upstream}}");
        let up = match refs {
            Some(refs) => refs.abbrev(&upstream),
            None => repo
                .git(["rev-parse", "--abbrev-ref", &upstream])
                .out_anyway(),
        };
        if !up.is_empty() {
            candidates.push(up);
        }
        candidates.push(branch.into());
    }
    let mut best: Option<(u64, String, String, String)> = None;
    let mut seen: HashSet<String> = HashSet::new();
    for via in candidates.iter().map(String::as_str).chain(MAINLINES) {
        let tip = if via.is_empty() {
            None
        } else {
            tip_of(repo, tips, via)
        };
        // Several names for one commit (origin/HEAD and origin/main, say) are one candidate.
        // The first name found wins, as an equal distance would.
        let Some(tip) = tip else { continue };
        if !seen.insert(tip.clone()) {
            continue;
        }
        let found = repo.git(["merge-base", head, &tip]).run();
        if !found.ok() {
            continue;
        }
        let base = found.trimmed();
        let distance: u64 = repo
            .git(["rev-list", "--count", &format!("{base}..{head}")])
            .out()?
            .parse()
            .unwrap_or(0);
        if best.as_ref().is_none_or(|(d, ..)| distance < *d) {
            best = Some((distance, base, abbrev_ref(repo, via, refs)?, tip));
        }
    }
    Ok(match best {
        Some((_, base, via, tip)) => Some((base, via, tip)),
        None => default_base(repo, head),
    })
}

/// The old base if nothing says otherwise, and asked, if anything does.
pub fn choose_base(
    repo: &Repo,
    source: &Session,
    head: &str,
    refs: Option<&Refs>,
) -> Result<String> {
    let mut tips = Tips::new();
    let names = names_for(repo, &source.base, source, head, &mut tips, refs)?;
    let best = guess(repo, head, &names, &mut tips, refs)?;
    if best.as_ref().is_some_and(|(base, ..)| *base == source.base) {
        return Ok(source.base.clone());
    }
    let said = if names.is_empty() {
        "no branch".to_string()
    } else {
        names.join(", ")
    };
    let header = vec![
        format!("Copying the review of {}", named(&source.working)),
        format!(
            "  old base  {}  ({said})  {}",
            abbrev(&source.base, 8),
            repo.objects.subject(&source.base)
        ),
        String::new(),
    ];
    if !interactive() {
        let place = best
            .as_ref()
            .map_or("somewhere else".to_string(), |(base, ..)| {
                abbrev(base, 8).to_string()
            });
        return Err(Refused(format!(
            "{} looks to be based on {place}, not on the old base {} ({said}). Pass --from <base> to say which.",
            named(head),
            abbrev(&source.base, 8)
        )));
    }
    let marks = BTreeMap::from([(source.base.clone(), "old base".to_string())]);
    pick_base(
        repo,
        head,
        best.as_ref(),
        &header,
        &marks,
        &repo.clean_lines(),
    )
}

// -- the copy

fn approved_tree(repo: &Repo, source: &Session) -> Result<String> {
    let active = repo.session();
    let mode = if active.is_some_and(|a| a.slug == source.slug) {
        repo.mode()
    } else {
        Mode::Write
    };
    source.approved_tree(repo, mode).ok_or_else(|| {
        Refused(format!(
            "cannot read the approvals of {}",
            named(&source.working)
        ))
    })
}

/// The new clean line and approved tree. Writes objects, and no refs.
pub fn carry(repo: &Repo, source: &Session, base: &str) -> Result<Carried> {
    let Some(old_tip) = repo.objects.rev(&source.clean) else {
        return Err(Refused(format!("{} does not exist", named(&source.clean))));
    };
    let approved = approved_tree(repo, source)?;
    if base == source.base {
        return Ok(Carried::new(old_tip, approved));
    }

    let span = format!("{}..{old_tip}", source.base);
    if !repo
        .git(["rev-list", "--first-parent", "--min-parents=2", &span])
        .out()?
        .is_empty()
    {
        return Err(Refused(format!(
            "{} has a merge on it, and a merge cannot be replayed onto a new base",
            named(&source.clean)
        )));
    }
    // (oid, subject), oldest first: one git for the lot, not one a commit.
    let out = repo
        .git([
            "log",
            "--no-show-signature",
            "--reverse",
            "--first-parent",
            "--format=%H%x1f%s",
            &span,
        ])
        .out()?;
    let commits: Vec<(String, String)> = out
        .lines()
        .map(|line| {
            let (oid, said) = line.split_once('\x1f').unwrap_or((line, ""));
            (oid.to_string(), said.to_string())
        })
        .collect();
    let mut result = Carried::new(base.into(), String::new());
    // The old commit the new tip stands for.
    let mut done = source.base.clone();
    let mut tip_tree = repo.objects.tree(base);
    for (i, (c, said)) in commits.iter().enumerate() {
        let (tree, conflicts) = merge_tree(&repo.runner, &format!("{c}^"), &result.tip, c)?;
        if conflicts.is_some_and(|c| !c.is_empty()) {
            result.uncommitted = commits[i..].iter().map(|(_, s)| s.clone()).collect();
            break;
        }
        if Some(&tree) == tip_tree.as_ref() {
            result.upstream.push(said.clone());
        } else {
            let (env, message) = metadata(&repo.runner, c)?;
            result.tip = commit_tree(
                &repo.runner,
                &tree,
                std::slice::from_ref(&result.tip),
                &message,
                &env,
                true,
            )?;
            tip_tree = Some(tree);
            result.replayed.push(said.clone());
        }
        done = c.clone();
    }

    // Everything approved since `done`, committed or not, onto the new tip.
    let theirs = commit_tree(
        &repo.runner,
        &approved,
        std::slice::from_ref(&old_tip),
        "approved",
        &[],
        false,
    )?;
    let (mut tree, conflicts) = merge_tree(&repo.runner, &done, &result.tip, &theirs)?;
    if let Some(conflicts) = conflicts.filter(|c| !c.is_empty()) {
        let paths: Vec<String> = conflicts.into_keys().collect();
        tree = ours_where_conflicted(repo, &tree, &result.tip, &paths)?;
        result.unreviewed = paths;
    }
    result.approved = tree;
    Ok(result)
}

/// The merged tree, with each conflicted path as the clean line has it. Neither approved nor
/// marked up, so it's simply unreviewed again.
fn ours_where_conflicted(repo: &Repo, tree: &str, tip: &str, paths: &[String]) -> Result<String> {
    let dir = std::env::temp_dir().join(format!(
        "curate-{}-{}",
        std::process::id(),
        abbrev(tree, 12)
    ));
    std::fs::create_dir_all(&dir)?;
    let index = dir.join("index");
    let written = (|| -> Result<String> {
        repo.git(["read-tree", tree]).index(&index).out()?;
        for path in paths {
            let entry = repo.git(["ls-tree", tip, "--", path]).out()?;
            if entry.is_empty() {
                repo.git(["update-index", "--force-remove", "--", path])
                    .index(&index)
                    .out()?;
            } else {
                let (mode, rest) = entry.split_once(' ').unwrap_or((&entry, ""));
                let oid = rest.split_whitespace().nth(1).unwrap_or("");
                repo.git([
                    "update-index",
                    "--cacheinfo",
                    &format!("{mode},{oid},{path}"),
                ])
                .index(&index)
                .out()?;
            }
        }
        repo.git(["write-tree"]).index(&index).out()
    })();
    let _ = std::fs::remove_dir_all(&dir);
    written
}

pub fn report(source: &Session, carried: &Carried) {
    say!("curate: copied the review of {}.", named(&source.working));
    what_carried(carried);
}

/// What happened to the clean line and the approvals on the way.
pub fn what_carried(carried: &Carried) {
    if !carried.replayed.is_empty() {
        say!(
            "        {} clean commit(s) replayed onto the new base.",
            carried.replayed.len()
        );
    }
    for s in &carried.upstream {
        say!("        dropped, already in the new base: {s}");
    }
    if !carried.uncommitted.is_empty() {
        say!(
            "        these conflicted on the new base and were not replayed; what of them carried is approved but not committed:"
        );
        for s in &carried.uncommitted {
            say!("          {s}");
        }
    }
    if !carried.unreviewed.is_empty() {
        say!("        approvals that did not carry, now unreviewed again:");
        for p in &carried.unreviewed {
            say!("          {p}");
        }
    }
}
