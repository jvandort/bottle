//! Repos: what a bottle needs to know about a git repo it's made with (a mount's), and how one is
//! named.
//!
//! What bottle keeps for the threads of a directory, a repo's or not, is its zone's (zones.rs).

use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::git::{bottle_git, git};
use crate::shell::quote as q;

#[derive(Debug, Clone, PartialEq)]
pub struct Repo {
    pub name: String,
    pub path: PathBuf,
}

impl Repo {
    pub fn new(name: impl Into<String>, path: impl Into<PathBuf>) -> Repo {
        Repo {
            name: name.into(),
            path: path.into(),
        }
    }

    pub fn key(&self) -> String {
        key(&self.name, &self.path)
    }
}

/// What tells the directory `path`, called `name`, from any other, one of its name too.
pub fn key(name: &str, path: &Path) -> String {
    format!("{name}-{}", path_hash(path))
}

/// Whether there's a repo with its toplevel at `path`.
pub fn is_there(path: &Path) -> bool {
    path.join(".git").exists()
}

pub fn path_hash(path: &Path) -> String {
    let digest = Sha256::digest(path.as_os_str().as_encoded_bytes());
    digest[..4].iter().map(|b| format!("{b:02x}")).collect()
}

/// What a repo is called: its origin remote's repo name, else its directory's, as something a bottle
/// may be named after.
pub(crate) fn fresh_name(toplevel: &Path) -> String {
    let from_origin = git(&["remote", "get-url", "origin"], Some(toplevel))
        .map(|url| name_from_url(&url))
        .unwrap_or_default();
    let raw = if from_origin.is_empty() {
        toplevel
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    } else {
        from_origin
    };
    usable(&raw)
}

/// `raw` as something a bottle may be named after: runs of what can't be in a name a '-', then no
/// '-', '.' or '_' at either end.
pub(crate) fn usable(raw: &str) -> String {
    let mut name = String::new();
    let mut in_run = false;
    for c in raw.chars() {
        if c.is_ascii_alphanumeric() || "._-".contains(c) {
            name.push(c);
            in_run = false;
        } else if !in_run {
            name.push('-');
            in_run = true;
        }
    }
    let name = name.trim_matches(|c| "-._".contains(c));
    if name.is_empty() {
        "repo".into()
    } else {
        name.into()
    }
}

/// The last path segment of a git URL, minus .git: https://host/org/name.git, git@host:org/name.git
/// and plain paths.
pub fn name_from_url(url: &str) -> String {
    let tail = url
        .trim_end_matches('/')
        .rsplit(['/', ':'])
        .next()
        .unwrap_or_default();
    tail.strip_suffix(".git").unwrap_or(tail).to_string()
}

// --- what a bottle needs of a repo ------------------------------------------------------

/// Where a bottle starts: a branch, or (branch None) a detached commit.
#[derive(Debug, Clone, PartialEq)]
pub struct Start {
    pub branch: Option<String>,
    pub commit: String,
}

/// origin's default branch; without one, whatever the checkout has checked out.
pub fn default_start(repo: &Repo) -> Result<Start, String> {
    if !has_ref(repo, "HEAD") {
        return Err(format!(
            "{} is a git repo that has no commits, so a bottle has nothing to check out. Commit \
             something first, or, if it's not meant to be a repo, remove its .git",
            repo.path.display()
        ));
    }
    for r in ["refs/remotes/origin/HEAD", "HEAD"] {
        let Ok(branch) = bottle_git(&["symbolic-ref", "--quiet", "--short", r], Some(&repo.path))
        else {
            continue;
        };
        let branch = branch
            .strip_prefix("origin/")
            .unwrap_or(&branch)
            .to_string();
        let commit = resolve_branch(repo, &branch)?;
        return Ok(Start {
            branch: Some(branch),
            commit,
        });
    }
    Ok(Start {
        branch: None,
        commit: bottle_git(
            &["rev-parse", "--verify", "HEAD^{commit}"],
            Some(&repo.path),
        )?,
    })
}

/// The commit `branch` points at: the local branch, else origin's.
pub fn resolve_branch(repo: &Repo, branch: &str) -> Result<String, String> {
    for r in [
        format!("refs/heads/{branch}"),
        format!("refs/remotes/origin/{branch}"),
    ] {
        let commit = format!("{r}^{{commit}}");
        if let Ok(commit) = bottle_git(
            &["rev-parse", "--verify", "--quiet", &commit],
            Some(&repo.path),
        ) {
            return Ok(commit);
        }
    }
    Err(format!(
        "{} has no branch {}",
        repo.name,
        crate::quoted(branch)
    ))
}

/// Where the repo's objects live; for a linked worktree, the main repo's.
pub fn objects_dir(repo: &Repo) -> Result<PathBuf, String> {
    // A repo's own .git, as nearly every one is, needs no asking: a linked worktree's is a file.
    let own = repo.path.join(".git");
    if own.join("HEAD").is_file() && own.join("objects").is_dir() && !own.join("commondir").exists()
    {
        return Ok(own.canonicalize().unwrap_or(own).join("objects"));
    }
    let common = bottle_git(&["rev-parse", "--git-common-dir"], Some(&repo.path))?;
    let dir = repo.path.join(common);
    Ok(dir.canonicalize().unwrap_or(dir).join("objects"))
}

/// Refuses a repo that borrows objects from another (`git clone --shared` or `--reference`). It names
/// where they are on this machine, which a bottle, given only the repo's own, can't reach.
pub fn check_complete(repo: &Repo) -> Result<(), String> {
    let borrows = objects_dir(repo)?.join("info/alternates");
    if !borrows.exists() {
        return Ok(());
    }
    Err(format!(
        "{} borrows objects from another repo, as `git clone --shared` and `--reference` have it do, and \
         bottle needs a repo that has all its own. Copy them into it with `git -C {} repack -a -d && rm {}`",
        repo.path.display(),
        q(&repo.path.to_string_lossy()),
        q(&borrows.to_string_lossy()),
    ))
}

fn has_ref(repo: &Repo, r: &str) -> bool {
    bottle_git(&["rev-parse", "--verify", "--quiet", r], Some(&repo.path)).is_ok()
}

/// The repo root, which `path` must be (not a subdirectory of it).
pub fn toplevel(path: &Path) -> Result<PathBuf, String> {
    if !path.is_dir() {
        return Err(format!("{} is not a directory", path.display()));
    }
    let toplevel = bottle_git(&["rev-parse", "--show-toplevel"], Some(path))
        .map(PathBuf::from)
        .map_err(|_| format!("{} is not a git repo", path.display()))?;
    // git reports the resolved path, so resolve ours (symlinks, /var -> /private/var) to compare.
    if path.canonicalize().ok().as_deref() != Some(toplevel.as_path()) {
        return Err(format!(
            "{} is inside a git repo; give its root instead: {}",
            path.display(),
            toplevel.display()
        ));
    }
    Ok(toplevel)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tempdir::{self, git as g};

    fn rev(repo: &Path, what: &str) -> String {
        g(&["-C", repo.to_str().unwrap(), "rev-parse", what])
    }

    #[test]
    fn a_checkout_starts_at_origins_default_branch() {
        let _env = tempdir::isolated();
        let tmp = tempdir::Dir::new();
        let origin = tempdir::repo(&tmp.path().join("origin"));
        g(&[
            "-C",
            origin.to_str().unwrap(),
            "branch",
            "-m",
            "main",
            "trunk",
        ]);
        let clone = tmp.path().join("clone");
        g(&[
            "clone",
            "-q",
            origin.to_str().unwrap(),
            clone.to_str().unwrap(),
        ]);
        g(&[
            "-C",
            clone.to_str().unwrap(),
            "switch",
            "-q",
            "-c",
            "elsewhere",
        ]);
        let start = default_start(&Repo::new("clone", &clone)).unwrap();
        assert_eq!(
            start,
            Start {
                branch: Some("trunk".into()),
                commit: rev(&origin, "trunk")
            }
        );
    }

    #[test]
    fn without_origin_its_the_checked_out_branch_or_commit() {
        let _env = tempdir::isolated();
        let tmp = tempdir::Dir::new();
        let path = tempdir::repo(&tmp.path().join("r"));
        let p = path.to_str().unwrap();
        let first = rev(&path, "HEAD");
        g(&["-C", p, "switch", "-q", "-c", "feature"]);
        g(&["-C", p, "commit", "-q", "--allow-empty", "-m", "on feature"]);
        let head = rev(&path, "HEAD");
        assert_eq!(
            default_start(&Repo::new("r", &path)).unwrap(),
            Start {
                branch: Some("feature".into()),
                commit: head
            }
        );
        g(&["-C", p, "checkout", "-q", "--detach", &first]);
        assert_eq!(
            default_start(&Repo::new("r", &path)).unwrap(),
            Start {
                branch: None,
                commit: first
            }
        );
        let empty = tmp.path().join("empty");
        g(&["init", "-q", empty.to_str().unwrap()]);
        assert_eq!(
            default_start(&Repo::new("empty", &empty))
                .unwrap_err()
                .split(',')
                .next(),
            Some(format!("{} is a git repo that has no commits", empty.display()).as_str())
        );
    }

    #[test]
    fn a_branch_is_the_repos_own_else_origins() {
        let _env = tempdir::isolated();
        let tmp = tempdir::Dir::new();
        let origin = tempdir::repo(&tmp.path().join("origin"));
        g(&["-C", origin.to_str().unwrap(), "branch", "remote-only"]);
        let clone = tmp.path().join("clone");
        g(&[
            "clone",
            "-q",
            origin.to_str().unwrap(),
            clone.to_str().unwrap(),
        ]);
        let repo = Repo::new("clone", &clone);
        assert_eq!(
            resolve_branch(&repo, "remote-only").unwrap(),
            rev(&origin, "remote-only")
        );
        g(&[
            "-C",
            clone.to_str().unwrap(),
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "local work",
        ]);
        assert_eq!(resolve_branch(&repo, "main").unwrap(), rev(&clone, "HEAD"));
        assert_eq!(
            resolve_branch(&repo, "nope").unwrap_err(),
            "clone has no branch \"nope\""
        );
    }

    #[test]
    fn a_linked_worktrees_objects_are_the_main_repos() {
        let _env = tempdir::isolated();
        let tmp = tempdir::Dir::new();
        let path = tempdir::repo(&tmp.path().join("main-repo"));
        let worktree = tmp.path().join("wt");
        g(&[
            "-C",
            path.to_str().unwrap(),
            "worktree",
            "add",
            "-q",
            worktree.to_str().unwrap(),
        ]);
        assert_eq!(
            objects_dir(&Repo::new("wt", &worktree)).unwrap(),
            path.join(".git/objects")
        );
    }

    #[test]
    fn named_after_a_urls_last_segment() {
        for (url, name) in [
            ("https://github.com/example/project.git", "project"),
            ("https://github.com/example/project", "project"),
            ("git@github.com:example/project.git", "project"),
            ("host:project.git", "project"),
            ("https://example.com/org/repo/", "repo"),
            ("/srv/git/tools.git", "tools"),
        ] {
            assert_eq!(name_from_url(url), name, "{url}");
        }
    }

    #[test]
    fn a_bottles_repo_is_a_repos_root_through_a_symlink_and_nothing_else() {
        let _env = tempdir::isolated();
        let tmp = tempdir::Dir::new();
        let repo = tempdir::repo(&tmp.path().join("project"));
        assert_eq!(toplevel(&repo).unwrap(), repo);
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&repo, &link).unwrap();
        assert_eq!(toplevel(&link).unwrap(), repo);
        let plain = tmp.path().join("plain");
        std::fs::create_dir(&plain).unwrap();
        assert_eq!(
            toplevel(&tmp.path().join("nope")).unwrap_err(),
            format!("{}/nope is not a directory", tmp.path().display())
        );
        assert_eq!(
            toplevel(&plain).unwrap_err(),
            format!("{} is not a git repo", plain.display())
        );
    }
}
