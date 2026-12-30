//! What a bottle is told of itself: its machine's environment, and its context (BOTTLE.md).

use std::collections::BTreeMap;
use std::path::Path;

use crate::control::{HEADS, Remote, UPSTREAM};
use crate::{advice, auth, features, specs};

use super::{Bottle, Mount, USER};

/// What a bottle's machine is created with: the stand-ins its features asked for, never
/// credentials; its permissions, as BOTTLE_PERMISSIONS, so the tools that use them know to offer
/// them; and where a login starts, as BOTTLE_WORKDIR (the base image's profile goes there).
///
/// BOTTLE_PERMISSIONS only says what bottle serve would allow: bottle serve checks the bottle's spec,
/// not this, so a bottle that sets it itself gains nothing.
///
/// Every exec sees these. SSH sessions only see /etc/environment, so the base image's entrypoint
/// mirrors there the ones BOTTLE_MIRROR_ENV names.
pub(super) fn machine_env(
    features: &[String],
    permissions: &[String],
    workdir: &str,
) -> Result<BTreeMap<String, String>, String> {
    let mut env = auth::standins_for(features)?;
    if !permissions.is_empty() {
        env.insert("BOTTLE_PERMISSIONS".into(), permissions.join(","));
    }
    env.insert("BOTTLE_WORKDIR".into(), workdir.into());
    let mirrored: Vec<String> = env.keys().cloned().collect();
    env.insert("BOTTLE_MIRROR_ENV".into(), mirrored.join(" "));
    Ok(env)
}

/// What the agent should know about its bottle, written to ~/BOTTLE.md when its workspace is set
/// up: what the bottle is, what its features give it, and nothing about how to work in it.
///
/// Agent-neutral: agent features point their own instruction files at it (the claude feature links
/// ~/.claude/CLAUDE.md to it).
///
/// How to work -- branches, pushing, merging -- is its creator's to say, in the context it adds;
/// this says what's there.
pub fn context(bottle: &Bottle) -> Result<String, String> {
    let mut lines = vec![format!(
        "# Bottle\n\nYou are `{USER}`, running in bottle `{}`, a sandboxed Linux VM with passwordless sudo.\n",
        bottle.name
    )];
    lines.extend(repos(&bottle.mounts));
    let mut more = Vec::new();
    for grant in &bottle.ssh {
        more.push(format!(
            "- `ssh {}` reaches bottle `{}` as `{USER}`, for a shell, a command, scp, or git over ssh.",
            grant.name, grant.bottle
        ));
    }
    let resolved = features::resolve(&bottle.features)?;
    if !more.is_empty() {
        lines.push(String::new());
        lines.extend(more);
    }
    // What the spec permits it beyond every bottle, by specs::PERMISSIONS' own word on each.
    let permissions = bottle.permissions();
    if !permissions.is_empty() {
        lines.push("\n## Permissions\n\nThe host lets this bottle do more than most:\n".into());
        for p in &permissions {
            if let Some((_, said)) = specs::PERMISSIONS.iter().find(|(name, _)| name == p) {
                lines.push(format!("- {said}"));
            }
        }
        if bottle.name != crate::zones::BROKER {
            lines.push(
                "
In your reach are the bottles of the threads in your zone, and in the zones
beneath it. A zone is a directory of the user's that has threads, such as a repo
or a directory of repos. Any bottle you message can answer you, and you can
answer any that messages you."
                    .into(),
            );
        }
    }
    // Each feature's own word on what it gives the agent (customizations.bottle.context).
    let told: Vec<(String, String)> = resolved
        .iter()
        .map(|f| (f.id.clone(), f.agent_context()))
        .filter(|(_, text)| !text.is_empty())
        .collect();
    if !told.is_empty() {
        lines.push("\n## Features".into());
        lines.extend(
            told.iter()
                .map(|(id, text)| format!("\n### Feature '{id}'\n\n{text}")),
        );
    }
    let text = lines.join("\n") + "\n";
    let text = if bottle.context.is_empty() {
        text
    } else {
        format!("{text}\n{}", bottle.context)
    };
    // By the spec it was made with, so whatever context it's given since, its disks are said.
    Ok(text + &advice::disks(&bottle.spec))
}

/// The bottle's repos, each a line, then their remotes, each said once, with the repos that have it
/// unless all do: a bottle's repos are mostly served alike, and an agent told the same thing per
/// repo reads it once per repo.
fn repos(mounts: &[Mount]) -> Vec<String> {
    if mounts.is_empty() {
        return vec!["This bottle has no repo.".into()];
    }
    let mut lines = vec!["You have these repos checked out:".to_string()];
    for mount in mounts {
        let at = match &mount.branch {
            Some(branch) => format!("on the `{branch}` branch"),
            None => "at a detached commit".into(),
        };
        let name = Path::new(&mount.repo)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        lines.push(format!("  - `{}` is `{name}`, {at}.", mount.path));
    }
    // Each remote by its name and what it is, in the order first met, with the repos that have it.
    let mut remotes: Vec<(String, String, Vec<&str>)> = Vec::new();
    for mount in mounts {
        for remote in &mount.remotes {
            let said = describe_remote(remote);
            match remotes
                .iter_mut()
                .find(|(name, what, _)| *name == remote.name && *what == said)
            {
                Some((_, _, paths)) => paths.push(&mount.path),
                None => remotes.push((remote.name.clone(), said, vec![&mount.path])),
            }
        }
    }
    if remotes.is_empty() {
        lines.push("They have no remotes.".into());
        return lines;
    }
    lines.push("Their remotes are served by the host:".into());
    for (name, what, paths) in remotes {
        let which = if paths.len() == mounts.len() {
            String::new()
        } else {
            let paths: Vec<String> = paths.iter().map(|p| format!("`{p}`")).collect();
            format!(" ({})", paths.join(", "))
        };
        lines.push(format!("  - `{name}`{which} {what}"));
    }
    lines
}

pub(super) fn describe_remote(remote: &Remote) -> String {
    let what = if remote.fetch == UPSTREAM {
        "is the repo's upstream, up to date whenever you fetch."
    } else if remote.fetch == HEADS {
        "has the user's own branches, as they stand in their repo."
    } else {
        "has persistent branches for this bottle."
    };
    match &remote.push {
        None => format!("{what} It's read-only."),
        // Fetching reads other refs than pushing writes (a two-lane exchange, say), so say so, or
        // an agent fetching to check its push finds nothing and pushes again.
        Some(push) => {
            let echo = if *push == remote.fetch {
                ""
            } else {
                " Fetching it doesn't show your own pushes."
            };
            // Writable is what a remote is unless it says otherwise, so only that's said.
            format!("{what}{echo}")
        }
    }
}
