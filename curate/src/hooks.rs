//! The three hooks, installing them, and what they do when git fires them.
//!
//! `post-index-change` is what makes an approval durable the instant it's made. `post-commit`
//! does the same for a commit, and `post-checkout` stands a review down when HEAD leaves it, so
//! that switching away needs no `curate write`.
//!
//! There was a fourth, `reference-transaction`, which brought the working line along when a fetch
//! moved its upstream while you read. It ran on every ref git moved, so it went: what moves a
//! working line under review is `curate git` (whoever runs it: you, or bottle following an agent's
//! push), and an older curate's is deleted where it's found (RETIRED).

use std::fs;
use std::os::unix::fs::PermissionsExt;

use std::path::Path;

use crate::error::Result;
use crate::executable;
use crate::gitcmd::HOOK_GUARD;
use crate::state::{Mode, Repo, read};

pub const HOOKS: [&str; 3] = ["post-index-change", "post-checkout", "post-commit"];
/// Hooks an older curate installed, deleted where they're still its.
const RETIRED: [&str; 1] = ["reference-transaction"];
const MARKER: &str = "# installed by curate; safe to delete";

/// The hook, which has to survive curate moving or going away.
///
/// It holds an absolute path, so a rename, a move, or a deleted checkout all leave it pointing at
/// nothing. The guard is what keeps that quiet. Without it, git prints an error on every commit
/// until someone works out where it's coming from.
///
/// It also answers the git curate runs itself without starting curate, which is most of the
/// times it fires.
pub fn script(name: &str, me: &str) -> String {
    format!(
        "#!/bin/sh\n{MARKER}\n\
         [ \"${HOOK_GUARD}\" = 1 ] && exit 0  # curate's own git\n\
         CURATE=\"{me}\"\n\
         [ -f \"$CURATE\" ] || exit 0        # curate moved or went away\n\
         \"$CURATE\" hook {name} \"$@\" || true\n\
         exit 0\n"
    )
}

/// The absolute path a hook has to name to reach this curate.
pub fn me() -> String {
    executable::path().to_string_lossy().into_owned()
}

/// Hooks curate isn't installed in, because you already had one there.
///
/// `install` leaves them alone and says so once. Once isn't enough: without `post-index-change`
/// an approval is only durable at the next command rather than the instant it's made, and that's
/// exactly the kind of quiet degradation you want told about every time you ask what's wrong.
pub fn foreign(repo: &Repo) -> Vec<&'static str> {
    let hooks = repo.gitdir.join("hooks");
    HOOKS
        .into_iter()
        .filter(|name| {
            let path = hooks.join(name);
            path.exists() && !read(&path).contains(MARKER)
        })
        .collect()
}

/// Write the hooks, or rewrite them if they name a curate that has moved.
///
/// Called from `start`, and again on every command, so a stale path repairs itself the next time
/// you run anything.
pub fn install(repo: &Repo, quiet: bool) -> Result<Vec<&'static str>> {
    let hooks = repo.gitdir.join("hooks");
    fs::create_dir_all(&hooks)?;
    let me = me();
    let mut written = Vec::new();
    for name in HOOKS {
        let path = hooks.join(name);
        let wanted = script(name, &me);
        if path.exists() {
            let current = read(&path);
            if !current.contains(MARKER) {
                if !quiet {
                    eprintln!(
                        "curate: leaving your existing {name} hook alone; add `{me} hook {name} \"$@\"` to it by hand."
                    );
                }
                continue;
            }
            if current == wanted.trim() {
                continue;
            }
        }
        fs::write(&path, &wanted)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
        written.push(name);
    }
    for name in RETIRED {
        let path = hooks.join(name);
        if path.exists() && read(&path).contains(MARKER) {
            fs::remove_file(&path)?;
        }
    }
    Ok(written)
}

/// Whether git ran this hook under curate's own git, which a hook answers by doing nothing.
pub fn under_curate() -> bool {
    std::env::var_os(HOOK_GUARD).is_some_and(|guard| guard == "1")
}

fn same_file(a: &Path, b: &Path) -> bool {
    let real = |p: &Path| {
        std::fs::canonicalize(p).unwrap_or_else(|_| std::path::absolute(p).unwrap_or(p.into()))
    };
    real(a) == real(b)
}

pub fn hook(repo: &Repo, args: &[String]) -> Result<i32> {
    if under_curate() {
        return Ok(0);
    }
    let Some((name, args)) = args.split_first() else {
        return Ok(0);
    };
    let Some(session) = repo.session() else {
        return Ok(0);
    };
    match name.as_str() {
        "post-index-change" => {
            // args are <updated_workdir> <updated_skipworktree>. A checkout updates the working
            // directory too, and fires this hook before HEAD has necessarily moved, so that flag
            // is the only thing that tells an approval apart from being yanked out. Recording
            // then would overwrite the approved set with whatever was just checked out.
            if args.first().is_some_and(|a| a == "1") {
                return Ok(0);
            }
            if let Some(live) = std::env::var_os("GIT_INDEX_FILE").filter(|live| !live.is_empty())
                && !same_file(Path::new(&live), &repo.gitdir.join("index"))
            {
                return Ok(0);
            }
            if repo.mode() == Mode::Read && repo.on(&session.clean) {
                session.record(repo, Mode::Read)?;
            }
        }
        "post-checkout" => {
            // Runs afterwards, so it can't prevent anything, and needn't. git has already
            // rewritten the live index, and the ref holds the rest.
            let flag = args.get(2).map_or("1", String::as_str);
            if flag != "1" || repo.consistent() {
                return Ok(0);
            }
            if repo.mode() == Mode::Read {
                // Standing down here rather than at the next command is what makes the next
                // `git switch` back to the working line ordinary.
                repo.recover()?;
            }
        }
        "post-commit" if repo.mode() == Mode::Read && repo.on(&session.clean) => {
            session.record(repo, Mode::Read)?;
        }
        _ => {}
    }
    Ok(0)
}
