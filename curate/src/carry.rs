//! Copying a review onto another working line. So far only what `status` needs from it: what a
//! person would call a commit.

use crate::error::Result;
use crate::gitcmd::{Git, git};
use crate::state::{Repo, Session, short};

/// Where a base is usually found, in the order a person would name it.
pub const MAINLINES: [&str; 5] = [
    "origin/HEAD",
    "origin/main",
    "origin/master",
    "main",
    "master",
];

/// Refs that would name the old base by the branches under review. True, and no help in finding
/// the line it came from.
pub fn excluded(repo: &Repo, source: &Session, head: &str) -> Vec<String> {
    let mut skip = repo.clean_lines();
    skip.push("refs/curate/*".into());
    for line in [source.working.as_str(), head] {
        skip.push(line.into());
        let up = Git::new([
            "rev-parse",
            "--symbolic-full-name",
            &format!("{}@{{upstream}}", short(line)),
        ])
        .out_anyway();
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

/// What a person would call this commit: the branches on it, and where it is on a mainline.
/// Failing both, whatever name-rev finds.
pub fn names_for(repo: &Repo, commit: &str, source: &Session, head: &str) -> Result<Vec<String>> {
    let skip = excluded(repo, source, head);
    // %(refname:short) is what `rev-parse --abbrev-ref` says, without a git a ref. With a remote,
    // a mainline commit has dozens on it.
    let on = git([
        "for-each-ref",
        "--points-at",
        commit,
        "--format=%(refname)%1f%(refname:short)",
        "refs/heads",
        "refs/remotes",
        "refs/tags",
    ])?;
    let mut names: Vec<String> = on
        .lines()
        .filter_map(|line| {
            let (reference, name) = line.split_once('\x1f').unwrap_or((line, ""));
            let skipped = skip.iter().any(|p| glob(p, reference)) || reference.ends_with("/HEAD");
            (!skipped).then(|| name.to_string())
        })
        .collect();
    for line in MAINLINES {
        let Some(tip) = repo.objects.rev(line) else {
            continue;
        };
        if Git::new(["merge-base", "--is-ancestor", commit, &tip]).ok() {
            let name = git(["rev-parse", "--abbrev-ref", line])?;
            if !names.contains(&name) {
                let ahead = git(["rev-list", "--count", &format!("{commit}..{tip}")])?;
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
    let found = Git::new(&args).out_anyway();
    Ok(match found.as_str() {
        "" | "undefined" => Vec::new(),
        _ => vec![found.strip_prefix("remotes/").unwrap_or(&found).to_string()],
    })
}
