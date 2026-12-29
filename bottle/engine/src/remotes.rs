//! What a bottle's remotes are: what a fetch of one sees, whether it takes a push, and under what
//! rules. git serves them (git http-backend, which bottle serve runs for a request), and this says
//! from where, in what namespace, and with what config (Access).
//!
//! What a fetch sees is one of three views: the upstream (the hub's refs/remotes/origin/*, served as
//! branches, plus tags, from a view written beside the hub, the hub fetching origin first), the hub's
//! own refs (heads), or the refs in one git namespace of the hub (ns/<namespace>).
//!
//! A remote that takes pushes writes one namespace, which confines the push: every ref receive-pack
//! resolves is inside it, and the hub's own refs aren't advertised. A push may force-push or delete.
//! bottle's hooks run (git_hooks.rs), by pushes.rs's rules: a push with no namespace is refused, what
//! one rewrote or deleted is kept as the branch's next version, and the hub's checked-out branches
//! follow it. The repo's own hooks never run.

use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::control::{Remote, Served, UPSTREAM};
use crate::log::log;

/// How long the hub's fetch of origin may take before a fetch goes on without it.
const PULL_THROUGH_TIMEOUT: Duration = Duration::from_secs(120);

/// What git serves a request for a remote with.
#[derive(Debug, Default)]
pub struct Access {
    /// The repo it's served from.
    pub root: PathBuf,
    /// The namespace it's confined to, if it is: GIT_NAMESPACE.
    pub namespace: Option<String>,
    pub config: Vec<(&'static str, String)>,
    pub env: Vec<(&'static str, String)>,
}

/// Why a push isn't taken.
#[derive(Debug)]
pub enum NoPush {
    /// The remote takes none. These of the repo's do.
    ReadOnly(Vec<String>),
    Failed(String),
}

impl fmt::Display for NoPush {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            NoPush::ReadOnly(others) if others.is_empty() => write!(f, "read-only"),
            NoPush::ReadOnly(others) => {
                write!(f, "read-only; push to {} instead", others.join(" or "))
            }
            NoPush::Failed(why) => write!(f, "{why}"),
        }
    }
}

/// Bottles' remotes, and the pull-through fetches of the repos they're of: one set, however many
/// share it.
#[derive(Clone, Default)]
pub struct Remotes {
    pulls: Arc<PullThroughs>,
}

impl Remotes {
    /// What a fetch of `remote`, of the hub at `git_dir`, is served with. With `pull`, the hub fetches
    /// origin first, if the upstream is what it sees: once a fetch, at its start.
    pub fn fetch(&self, git_dir: &Path, remote: &Remote, pull: bool) -> Result<Access, String> {
        let root = if remote.fetch == UPSTREAM {
            if pull {
                pull_through(&self.pulls, git_dir);
            }
            write_view(git_dir, &default_view_dir(git_dir))
                .map_err(|e| format!("writing {}'s view failed: {e}", git_dir.display()))?
        } else {
            git_dir.to_path_buf()
        };
        Ok(Access {
            root,
            namespace: remote.fetch_namespace().map(String::from),
            config: vec![
                // A fetch may leave out what it doesn't need yet, as a repo given to a running thread
                // does (bottles::Mount::blobless), and ask for it later.
                ("uploadpack.allowFilter", "true".into()),
                // Whatever the request turns out to be to git, it's no push: git http-backend takes one
                // from a user it's told of (REMOTE_USER), unless it's told not to.
                ("http.receivepack", "false".into()),
            ],
            env: vec![],
        })
    }
}

/// Has `serve` serve a push to `remote`, of `repo` whose hub is at `git_dir`, with what it's given:
/// into the remote's namespace, under bottle's rules, the hub's branches following. `lands` is whether
/// it's the request that brings the push, and not the one before it that asks what's there. What the
/// hooks said is logged.
pub fn push<T>(
    repo: &Served,
    git_dir: &Path,
    remote: &Remote,
    lands: bool,
    serve: impl FnOnce(&Access) -> T,
) -> Result<T, NoPush> {
    let Some(namespace) = remote.push_namespace() else {
        let writable = repo.remotes.iter().filter(|r| r.push.is_some());
        return Err(NoPush::ReadOnly(writable.map(|r| r.name.clone()).collect()));
    };
    let hooks = crate::git_hooks::hooks_dir()
        .map_err(|e| NoPush::Failed(format!("can't write bottle's hooks: {e}")))?;
    let mut access = Access {
        root: git_dir.to_path_buf(),
        namespace: Some(namespace.into()),
        config: vec![
            ("http.receivepack", "true".into()),
            // bottle's rules; the repo's own hooks never run.
            ("core.hooksPath", hooks.display().to_string()),
            ("receive.fsckObjects", "true".into()),
            // A push may rewrite or delete a branch: what it was is kept as the branch's next version
            // (pushes.rs), so nothing pushed is lost, and no history is made up without a record of
            // what it replaced. Refs outside refs/heads get no reflog by default.
            ("core.logAllRefUpdates", "always".into()),
            // A bottle pushing `main` writes its lane's main, but git compares the unnamespaced name
            // against the hub's checked-out branch and would refuse it.
            ("receive.denyCurrentBranch", "ignore".into()),
        ],
        env: vec![],
    };
    // Where the post-receive hook says what it did.
    let hook_log = lands.then(|| {
        std::env::temp_dir().join(format!(
            "bottle-follow-{}-{}.log",
            std::process::id(),
            unique()
        ))
    });
    if let Some(path) = &hook_log {
        access
            .env
            .push(("BOTTLE_GIT_HOOK_LOG", path.display().to_string()));
    }
    // The curate it asks about reviews, if bottle's told of one (review.rs); else curate on PATH.
    if let Ok(curate) = std::env::var("BOTTLE_CURATE") {
        access.env.push(("BOTTLE_CURATE", curate));
    }
    let served = serve(&access);
    if let Some(path) = hook_log {
        for line in fs::read_to_string(&path).unwrap_or_default().lines() {
            log!("bottle.egress", "{}: {line}", git_dir.display());
        }
        let _ = fs::remove_file(path);
    }
    Ok(served)
}

fn unique() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Where the upstream view of `git_dir` is: in bottle's home, by a hash of where the hub is.
fn default_view_dir(git_dir: &Path) -> PathBuf {
    let digest: String = Sha256::digest(git_dir.display().to_string().as_bytes())
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect();
    crate::home().join("views").join(format!("{digest}.git"))
}

/// (Re)writes the upstream view of `git_dir` at `view`, from the hub's refs right now: a tiny bare
/// repo whose objects are the hub's own (objects/info/alternates), so nothing is copied; only
/// packed-refs (refs/remotes/origin/*, as branches, and tags) really changes.
fn write_view(git_dir: &Path, view: &Path) -> std::io::Result<PathBuf> {
    let out = Command::new("git")
        .arg("--git-dir")
        .arg(git_dir)
        .args([
            "for-each-ref",
            "--format=%(objectname) %(refname)",
            "refs/remotes/origin",
            "refs/tags",
        ])
        .output()?;
    if !out.status.success() {
        return Err(std::io::Error::other(
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ));
    }
    let listed = String::from_utf8_lossy(&out.stdout).into_owned();
    let refs: Vec<(&str, &str)> = listed.lines().filter_map(|l| l.split_once(' ')).collect();
    let mut view_refs: Vec<(String, String)> = refs
        .iter()
        .filter(|(_, r)| r.starts_with("refs/remotes/origin/") && *r != "refs/remotes/origin/HEAD")
        .map(|(sha, r)| {
            (
                sha.to_string(),
                format!("refs/heads/{}", &r["refs/remotes/origin/".len()..]),
            )
        })
        .collect();
    view_refs.extend(
        refs.iter()
            .filter(|(_, r)| r.starts_with("refs/tags/"))
            .map(|(s, r)| (s.to_string(), r.to_string())),
    );
    let head = ["refs/heads/main", "refs/heads/master"]
        .into_iter()
        .find(|h| view_refs.iter().any(|(_, r)| r == h))
        .unwrap_or("refs/heads/main");
    fs::create_dir_all(view.join("objects/info"))?;
    fs::create_dir_all(view.join("refs"))?;
    write(
        &view.join("config"),
        "[core]\n\trepositoryformatversion = 0\n\tbare = true\n",
    )?;
    write(
        &view.join("objects/info/alternates"),
        &format!("{}\n", git_dir.join("objects").display()),
    )?;
    write(&view.join("HEAD"), &format!("ref: {head}\n"))?;
    view_refs.sort_by(|a, b| a.1.cmp(&b.1));
    let packed: String = view_refs
        .iter()
        .map(|(sha, r)| format!("{sha} {r}\n"))
        .collect();
    write(
        &view.join("packed-refs"),
        &format!("# pack-refs with: sorted \n{packed}"),
    )?;
    Ok(view.to_path_buf())
}

/// Replaces `path` whole: a concurrent request reads all of the old file or all of the new.
fn write(path: &Path, text: &str) -> std::io::Result<()> {
    let staging = path.with_file_name(format!(
        ".{}.{}.{}.tmp",
        path.file_name().unwrap().to_string_lossy(),
        std::process::id(),
        unique()
    ));
    fs::write(&staging, text)?;
    fs::rename(staging, path)
}

/// A repo's pull-through fetches: whether one's running, how many have started and finished.
#[derive(Default)]
struct Pulls {
    state: Mutex<(bool, u64, u64)>,
    changed: Condvar,
}

/// Every repo's pull-through fetches, by its git dir.
#[derive(Default)]
struct PullThroughs(Mutex<HashMap<PathBuf, Arc<Pulls>>>);

/// `git fetch origin` in the hub, one that starts after this was asked for: fetches of one repo
/// share, so each sees origin as it was when it asked, and a repo has at most one fetch running and
/// one waiting, however many bottles fetch at once.
fn pull_through(pulls: &PullThroughs, git_dir: &Path) {
    let pulls = pulls
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(git_dir.to_path_buf())
        .or_default()
        .clone();
    let mut state = pulls.state.lock().unwrap_or_else(|e| e.into_inner());
    let wanted = state.1 + 1;
    while state.2 < wanted {
        if state.0 {
            state = pulls.changed.wait(state).unwrap_or_else(|e| e.into_inner());
            continue;
        }
        state.0 = true;
        state.1 += 1;
        drop(state);
        fetch_origin(git_dir);
        state = pulls.state.lock().unwrap_or_else(|e| e.into_inner());
        state.0 = false;
        state.2 = state.1;
        pulls.changed.notify_all();
    }
}

/// With the controller's network and credentials, never prompting, and never failing the bottle's
/// request: if it can't fetch, the bottle gets what the hub has.
fn fetch_origin(git_dir: &Path) {
    let child = Command::new("git")
        .arg("--git-dir")
        .arg(git_dir)
        .args(["fetch", "--quiet", "origin"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn();
    let Ok(mut child) = child else {
        log!(
            "bottle.egress",
            "pull-through: git fetch origin in {} failed to start",
            git_dir.display()
        );
        return;
    };
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    let mut said = String::new();
                    if let Some(mut stderr) = child.stderr.take() {
                        let _ = stderr.read_to_string(&mut said);
                    }
                    log!(
                        "bottle.egress",
                        "pull-through: git fetch origin in {} failed: {}",
                        git_dir.display(),
                        said.trim()
                    );
                }
                return;
            }
            Ok(None) if started.elapsed() > PULL_THROUGH_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                log!(
                    "bottle.egress",
                    "pull-through: git fetch origin in {} timed out",
                    git_dir.display()
                );
                return;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remote(spec: &str) -> Remote {
        Remote::parse(spec).unwrap()
    }

    fn repo(remotes: &[&str]) -> Served {
        Served {
            git_dir: Some("/r".into()),
            remotes: remotes.iter().map(|r| remote(r)).collect(),
            at: String::new(),
        }
    }

    #[test]
    fn a_push_to_a_read_only_remote_isnt_served_and_says_where_one_would_be() {
        let refused = |remotes: &[&str]| {
            let repo = repo(remotes);
            push(&repo, Path::new("/r"), &repo.remotes[0], true, |_| ())
                .unwrap_err()
                .to_string()
        };
        assert_eq!(refused(&["origin:fetch=upstream"]), "read-only");
        assert_eq!(
            refused(&[
                "origin:fetch=upstream",
                "agent:fetch=ns/t-out,push=ns/t-out"
            ]),
            "read-only; push to agent instead"
        );
    }

    #[test]
    fn a_push_is_served_in_its_namespace_with_bottles_hooks() {
        let _home = crate::tempdir::isolated();
        let repo = repo(&["agent:fetch=ns/seen,push=ns/written"]);
        push(&repo, Path::new("/r"), &repo.remotes[0], false, |access| {
            assert_eq!(access.root, Path::new("/r"));
            assert_eq!(access.namespace.as_deref(), Some("written"));
            let hooks = crate::git_hooks::hooks_dir().unwrap().display().to_string();
            assert!(access.config.contains(&("core.hooksPath", hooks)));
        })
        .unwrap();
    }

    #[test]
    fn a_fetch_sees_its_namespace_or_the_hubs_own() {
        let fetch = |spec| Remotes::default().fetch(Path::new("/r"), &remote(spec), true);
        let access = fetch("agent:fetch=ns/seen,push=ns/written").unwrap();
        assert_eq!(access.root, Path::new("/r"));
        assert_eq!(access.namespace.as_deref(), Some("seen"));
        let access = fetch("host:fetch=heads").unwrap();
        assert_eq!(
            (access.root.as_path(), access.namespace),
            (Path::new("/r"), None)
        );
    }
}
