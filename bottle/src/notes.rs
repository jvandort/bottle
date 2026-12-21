//! A thread's notes: a repo its agent keeps, and you read in Obsidian.
//!
//! Every thread has one, at <thread>/notes in its bottle directory (store.rs), made the first time
//! it's wanted: checked out in the thread's bottle at /notes, where the agent commits to main and
//! pushes it to its `agent` remote, the notes repo's own lane. Your copy's main tracks that lane
//! (remote `bottle`), so bottle's follow keeps the notes you open in Obsidian current.
//!
//! They're the thread's for good: they move with a rename, since they're in the thread's directory;
//! a delete leaves them; and a new thread of the same name finds them. The lane's namespaces are
//! named once for all, notes-out and notes-in, since the repo is one thread's alone.
//!
//! Beside them, every thread has two stores of notes it shares (Shared): the repo's, for agents
//! working in that repo, at /repo-notes, and the global, for agents in any repo, at /global-notes.
//! Shared is why they're yours to approve: what one thread writes there, every thread reads. So
//! each is a repo with a lane per thread, as a thread's repo has: the bottle checks out your main
//! (`host`), and proposes on branches it pushes to its lane (`agent`), which you review and merge,
//! or not. Nothing a thread writes reaches another but by your merge.
//!
//! In each, `rules/` is what Claude is given without asking (the claude feature links
//! ~/.claude/rules/repo and ~/.claude/rules/global to them): a rule loads with every session, or,
//! with `paths:`, when a file it names is read. The rest is read when wanted. So a change under
//! `rules/` is one to every agent's context, and is reviewed as such.
//!
//! Like a thread's own notes, they're kept for good: a thread's lane in them moves with a rename,
//! and a delete leaves it, with whatever the thread proposed and you haven't merged.

use std::fs;
use std::path::{Path, PathBuf};

use crate::git::git;
use crate::lanes;
use crate::repos::Repo;

/// Where a thread's bottle has them.
pub const MOUNT: &str = "/notes";
const REMOTE: &str = "bottle";
pub const OUT: &str = "notes-out";
pub const IN: &str = "notes-in";
/// The remote a bottle's /notes main tracks: the agent's lane, where it pushes.
pub const PUSHED_TO: &str = "agent";
/// The remote a bottle's shared notes' main tracks: the user's own branches, their approved main.
pub const APPROVED: &str = "host";
/// What Obsidian writes for whoever has the vault open: theirs, not the notes.
const GITIGNORE: &str = ".obsidian/\n.trash/\n";
/// Where the shared stores are mounted.
pub const REPO_MOUNT: &str = "/repo-notes";
pub const GLOBAL_MOUNT: &str = "/global-notes";
/// The repo's store, in the repo's bottle directory: a name no thread can have (threads::create).
pub const REPO_STORE: &str = "repo-notes";
/// Each line of an index, one per thread that added it, is kept when two merge: git's own union.
const GITATTRIBUTES: &str = "rules/index.md merge=union\n";

/// The notes mount's remotes in the bottle: your main, its lane, and yours.
pub fn remotes() -> Vec<String> {
    vec![
        "host:fetch=heads".into(),
        format!("agent:fetch=ns/{OUT},push=ns/{OUT}"),
        format!("user:fetch=ns/{IN}"),
    ]
}

/// The notes repo at `path`, made with its first commit if it isn't there; its lane and tracking
/// set.
pub fn ensure(path: &Path, first: &str) -> Result<PathBuf, String> {
    init(path, first, &[(".gitignore", GITIGNORE)])?;
    lanes::register_remote(path, REMOTE, OUT, IN)?;
    // Config alone: the tracking branch needn't exist yet for a push to find the branch that tracks
    // it.
    git(&["config", "branch.main.remote", REMOTE], Some(path))?;
    git(
        &["config", "branch.main.merge", "refs/heads/main"],
        Some(path),
    )?;
    Ok(path.to_path_buf())
}

/// Whether the notes at `path` hold nothing but their first commit: no other on any ref (a lane's
/// included), and nothing changed or added beside it.
pub fn is_empty(path: &Path) -> bool {
    git(&["rev-list", "--count", "--all"], Some(path)).is_ok_and(|n| n == "1")
        && git(
            &["status", "--porcelain", "--untracked-files=all"],
            Some(path),
        )
        .is_ok_and(|s| s.is_empty())
}

/// The shared store at `path`, made if it isn't there yet: a repo's (its first commit "The repo's
/// notes") or the global ("The global notes"), as a thread's start would make it, but with no lane.
pub fn ensure_store(path: &Path) -> Result<(), String> {
    let first = if path == global_path() {
        "The global notes"
    } else {
        "The repo's notes"
    };
    init(
        path,
        first,
        &[(".gitignore", GITIGNORE), (".gitattributes", GITATTRIBUTES)],
    )
}

/// A notes repo at `path`, made with its first commit, of `files`, if it isn't there.
fn init(path: &Path, first: &str, files: &[(&str, &str)]) -> Result<(), String> {
    let failed = |e: std::io::Error| format!("{}: {e}", path.display());
    if path.join(".git").exists() {
        return Ok(());
    }
    fs::create_dir_all(path).map_err(failed)?;
    git(&["init", "-q", "-b", "main", &path.to_string_lossy()], None)?;
    for (name, content) in files {
        fs::write(path.join(name), content).map_err(failed)?;
        git(&["add", name], Some(path))?;
    }
    // Obsidian's settings for it, so Obsidian takes it for a vault it knows, not a new one (see
    // obsidian.rs).
    fs::create_dir_all(path.join(".obsidian")).map_err(failed)?;
    // bottle's commit, not yours, so it isn't signed: your commit.gpgSign would have your key (an SSH
    // agent, say) asked to sign it.
    git(
        &[
            "-c",
            "user.name=bottle",
            "-c",
            "user.email=bottle@localhost",
            "-c",
            "commit.gpgSign=false",
            "commit",
            "-q",
            "-m",
            first,
        ],
        Some(path),
    )?;
    Ok(())
}

/// A store of notes threads share, as one thread sees it: where it's mounted and kept, and the
/// thread's lane in it, whose namespaces are `<prefix>-out` and `<prefix>-in`, and your remote for
/// it.
pub struct Shared {
    pub mount: &'static str,
    pub path: PathBuf,
    prefix: String,
    remote: String,
    first: &'static str,
}

/// The stores `thread` of `repo` shares: the repo's, where a lane is the thread's own, as in the
/// repo (`bottle/<thread>`); and the global, where every repo's threads have theirs
/// (`bottle/<repo key>/<thread>`).
pub fn shared(repo: &Repo, thread: &str) -> [Shared; 2] {
    [
        Shared {
            mount: REPO_MOUNT,
            path: repo.directory().join(REPO_STORE),
            prefix: thread.into(),
            remote: lanes::remote_name(thread),
            first: "The repo's notes",
        },
        Shared {
            mount: GLOBAL_MOUNT,
            path: global_path(),
            prefix: format!("{}-{thread}", repo.key()),
            remote: lanes::remote_name(&format!("{}/{thread}", repo.key())),
            first: "The global notes",
        },
    ]
}

/// Where the global notes are kept: bottle's.
pub fn global_path() -> PathBuf {
    crate::home().join("global-notes")
}

impl Shared {
    /// Its remotes in the bottle: your main, the thread's lane, and yours.
    pub fn remotes(&self) -> Vec<String> {
        let (out, in_) = (
            lanes::namespace(&self.prefix, lanes::OUT),
            lanes::namespace(&self.prefix, lanes::IN),
        );
        vec![
            "host:fetch=heads".into(),
            format!("agent:fetch=ns/{out},push=ns/{out}"),
            format!("user:fetch=ns/{in_}"),
        ]
    }

    /// The store, made if it isn't there, with the thread's lane and your remote for it.
    pub fn ensure(&self) -> Result<PathBuf, String> {
        init(
            &self.path,
            self.first,
            &[(".gitignore", GITIGNORE), (".gitattributes", GITATTRIBUTES)],
        )?;
        lanes::register_remote(
            &self.path,
            &self.remote,
            &lanes::namespace(&self.prefix, lanes::OUT),
            &lanes::namespace(&self.prefix, lanes::IN),
        )?;
        Ok(self.path.clone())
    }
}

/// Move `old`'s lanes in the stores it shares to `new`'s, in those there are.
pub fn rename_shared(repo: &Repo, old: &str, new: &str) -> Result<(), String> {
    for (from, to) in shared(repo, old).iter().zip(shared(repo, new).iter()) {
        if from.path.join(".git").exists() {
            lanes::rename_lane(
                &from.path,
                (&from.prefix, &from.remote),
                (&to.prefix, &to.remote),
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Your config signs your commits, with a key that can't: bottle's first commit is made anyway,
    /// unsigned.
    #[test]
    fn the_first_commit_isnt_signed_whatever_your_config_says() {
        let env = crate::tempdir::isolated();
        let tmp = crate::tempdir::Dir::new();
        let config = tmp.path().join("gitconfig");
        fs::write(
            &config,
            "[commit]\n\tgpgSign = true\n[gpg]\n\tformat = ssh\n[user]\n\tsigningKey = /nonexistent/key\n",
        )
        .unwrap();
        crate::tempdir::set(&env, "GIT_CONFIG_GLOBAL", config.to_str().unwrap());
        let path = tmp.path().join("notes");
        init(&path, "first", &[(".gitignore", GITIGNORE)]).unwrap();
        let signature = git(&["log", "-1", "--format=%G?"], Some(&path)).unwrap();
        assert_eq!(signature, "N");
    }
}
