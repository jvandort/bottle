//! Repos: what bottle knows about each repo it has been used in, and what a bottle needs to know about
//! a repo it's made with (a mount's).
//!
//! There's no registering a repo: the first bottle command in one gives it a directory,
//! ~/.bottle/<key>/. The key is the repo's name and a hash of its path, `<name>-<hash>`: readable,
//! and two repos with the same name never collide. The path is the toplevel as `git rev-parse
//! --show-toplevel` gives it, which on macOS resolves symlinks and has the casing that's on disk, so
//! however the repo's directory is typed, the key is the same. Moving a repo orphans what bottle
//! knows about it; that's for later.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::git::{bottle_git, git};
use crate::lock::{Held, Lock};
use crate::shell::quote as q;
use crate::specs::Spec;
use crate::store;

/// What bottle needs in every thread's bottle, by feature, and what for: every repo's spec has them,
/// one saved before they were needed too, and none can be taken away.
pub const REQUIRED_FEATURES: [(&str, &str); 1] =
    [("tools", "shpool, which every thread's sessions run in")];
/// What a new repo's bottles get until `bottle configure` says otherwise.
pub const DEFAULT_MEMORY: &str = "2G";
/// Under bottle's home, the repos bottle owns (owned_path).
const OWNED: &str = "repos";
/// Which of a thread's bottles something is of. What either has is said, kept and shown the same way:
/// the repo's for its threads, over a new one's, and a thread's own over that.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Which {
    /// The thread's own bottle.
    Own,
    /// Its sidecar, which it has only if it's given one, and which runs no sessions.
    Sidecar,
}

impl Which {
    /// What one has while nothing's said of it: what bottle needs in it, and memory, which every
    /// spec gives.
    pub fn default_spec(self) -> Spec {
        Spec {
            features: match self {
                Which::Own => with_required(Vec::new()),
                Which::Sidecar => Vec::new(),
            },
            memory: DEFAULT_MEMORY.into(),
            ..Spec::default()
        }
    }
}

/// `spec`, if it's one that `which` of a repo's threads' bottles can be made from.
pub fn check_repo_spec(spec: Spec, which: Which) -> Result<Spec, String> {
    if !spec.labels.is_empty() {
        return Err(
            "a repo's spec can't give labels: each of its threads' bottles has bottle's, saying which \
             thread it is"
                .into(),
        );
    }
    if !spec.permissions.is_empty() && which == Which::Sidecar {
        return Err("a sidecar can't have permissions: it runs no session to use them".into());
    }
    use crate::specs::{GLOBAL_NOTES, NOTES, REPO_NOTES, WORKSPACE};
    let checkouts = [WORKSPACE, NOTES, REPO_NOTES, GLOBAL_NOTES];
    for (path, _) in spec.mounted() {
        if let Some(dir) = checkouts.iter().find(|dir| crate::specs::within(path, dir)) {
            return Err(format!(
                "a disk can't be at {path}: a thread's bottle has its checkouts at {dir}"
            ));
        }
    }
    let there = feature_names(&spec);
    for (feature, why) in REQUIRED_FEATURES {
        if !there.iter().any(|f| f == feature) && which == Which::Own {
            return Err(format!(
                "bottle's threads need the {feature} feature: {why}"
            ));
        }
    }
    Ok(spec)
}

fn feature_names(spec: &Spec) -> Vec<String> {
    spec.features
        .iter()
        .map(|f| name_of(f).to_string())
        .collect()
}

/// A feature spec's name: what's before its options.
pub fn name_of(feature: &str) -> &str {
    feature.split(':').next().unwrap_or(feature)
}

/// `features`, and any of bottle's REQUIRED_FEATURES they lack.
pub fn with_required(features: Vec<String>) -> Vec<String> {
    let mut result = features;
    for (feature, _) in REQUIRED_FEATURES {
        if !result.iter().any(|f| name_of(f) == feature) {
            result.push(feature.to_string());
        }
    }
    result
}

/// `current` with `given` added: a feature given again replaces its options, where it was.
pub fn merge_features(current: &[String], given: &[String]) -> Vec<String> {
    let mut merged: Vec<(String, String)> = Vec::new();
    for spec in current.iter().chain(given) {
        let name = name_of(spec).to_string();
        match merged.iter_mut().find(|(n, _)| *n == name) {
            Some(entry) => entry.1 = spec.clone(),
            None => merged.push((name, spec.clone())),
        }
    }
    merged.into_iter().map(|(_, spec)| spec).collect()
}

/// The broker's repo, bottle's own (broker.rs).
pub const BROKER: &str = "broker";

/// What a thread has that the repo's settings don't, or a sidecar has that a new one doesn't (its
/// base): features it adds or changes the options of (by name: one can't be taken away), disks it
/// adds or changes the size of (by path: the same, and its root's too), permissions it adds (the
/// same), and its own memory, runner and nested virtualization. What it doesn't say, it has as its base has
/// it, as that is when a bottle's made.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(from = "WrittenSettings")]
pub struct Settings {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub features: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner: Option<String>,
    /// Whether it has nested virtualization, to run VMs of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nested: Option<bool>,
    /// Its disks' sizes, by path, `/` its root's.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub disks: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub permissions: Vec<String>,
}

/// Settings as they're written: as Settings are, or as they were before disks were one thing, its
/// root's size `disk`.
#[derive(Deserialize)]
struct WrittenSettings {
    #[serde(default)]
    features: Vec<String>,
    #[serde(default)]
    memory: Option<String>,
    #[serde(default)]
    disk: Option<String>,
    #[serde(default)]
    runner: Option<String>,
    #[serde(default)]
    nested: Option<bool>,
    #[serde(default)]
    disks: BTreeMap<String, String>,
    #[serde(default)]
    permissions: Vec<String>,
}

impl From<WrittenSettings> for Settings {
    fn from(written: WrittenSettings) -> Settings {
        Settings {
            features: written.features,
            memory: written.memory,
            runner: written.runner,
            nested: written.nested,
            disks: crate::specs::disks_of(written.disk, written.disks),
            permissions: written.permissions,
        }
    }
}

impl Settings {
    /// `base`, a spec, with these over it.
    pub fn over(&self, base: &Spec) -> Spec {
        let mut spec = base.clone();
        spec.features = merge_features(&base.features, &self.features);
        if let Some(memory) = &self.memory {
            spec.memory = memory.clone();
        }
        if let Some(nested) = self.nested {
            spec.nested = nested;
        }
        spec.disks.extend(self.disks.clone());
        spec.permissions.extend(self.permissions.clone());
        spec.permissions.sort();
        spec.permissions.dedup();
        spec
    }

    /// The spec a thread's bottle, or its sidecar, is made from: the repo's, with these over it.
    pub fn spec(&self, repo: &Repo, which: Which) -> Result<Spec, String> {
        Ok(self.over(&repo.spec_for(which)?))
    }

    /// Where a thread's bottle, or its sidecar, is made: its own runner, else the repo's
    /// (Repo::runner_for says what None is).
    pub fn runner(&self, repo: &Repo, which: Which) -> Result<Option<String>, String> {
        match &self.runner {
            Some(runner) => Ok(Some(runner.clone())),
            None => repo.runner_for(which),
        }
    }

    /// Whether it says anything of a spec: else its spec is its base's.
    pub fn changes_spec(&self) -> bool {
        let spec = Settings {
            runner: None,
            ..self.clone()
        };
        spec != Settings::default()
    }
}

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
        format!("{}-{}", self.name, path_hash(&self.path))
    }

    pub fn directory(&self) -> PathBuf {
        crate::home().join(self.key())
    }

    fn spec_path(&self) -> PathBuf {
        self.directory().join("spec.json")
    }

    fn record_path(&self) -> PathBuf {
        self.directory().join("repo.json")
    }

    /// The repo's bottle spec, as last saved; None until it has one. One saved before bottle needed a
    /// feature (REQUIRED_FEATURES) has it.
    pub fn spec(&self) -> Result<Option<Spec>, String> {
        let Some(spec) = store::read_json(&self.spec_path())? else {
            return Ok(None);
        };
        let mut spec: Spec = serde_json::from_value(spec)
            .map_err(|e| format!("{}: {e}", self.spec_path().display()))?;
        spec.features = with_required(spec.features);
        Ok(Some(spec))
    }

    /// The lock on its settings, held while they're read and written, so that what one writer
    /// changes another doesn't undo. Each change is short.
    fn lock(&self) -> Result<Held, String> {
        let dir = self.directory();
        fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        Lock::at(dir.join("repo.lock")).wait("changing its settings")
    }

    /// Give the repo its directory, if it hasn't one yet.
    pub fn remember(&self) -> Result<(), String> {
        if self.record_path().exists() {
            return Ok(());
        }
        self.change_record(|_, _, _| Ok(()))
    }

    /// Its record, as `change` changes its runner, other repos, and sidecar settings, as they are
    /// once its lock is held: only what `change` sets is set.
    fn change_record<T>(
        &self,
        change: impl FnOnce(
            &mut Option<String>,
            &mut Vec<OtherRepo>,
            &mut Settings,
        ) -> Result<T, String>,
    ) -> Result<T, String> {
        let _held = self.lock()?;
        let (mut runner, mut repos, mut sidecar) = (self.runner()?, self.repos()?, self.sidecar()?);
        let changed = change(&mut runner, &mut repos, &mut sidecar)?;
        let record = Record {
            name: &self.name,
            path: self.path.to_string_lossy().into_owned(),
            runner: runner.as_deref().filter(|r| !r.is_empty()),
            repos: &repos,
            sidecar: &sidecar,
        };
        store::write_json(&self.record_path(), &record)?;
        Ok(changed)
    }

    /// The spec `which` of its threads' bottles are made from, but for what a thread says itself.
    pub fn spec_for(&self, which: Which) -> Result<Spec, String> {
        let base = which.default_spec();
        Ok(match which {
            Which::Own => self.spec()?.unwrap_or(base),
            Which::Sidecar => self.sidecar()?.over(&base),
        })
    }

    /// The spec `which` of its threads' bottles are made from, as `change` makes it of what it is
    /// once the repo's lock is held, saved if that's not what's saved.
    pub fn update_spec_for(
        &self,
        which: Which,
        change: impl FnOnce(&Spec) -> Result<Spec, String>,
    ) -> Result<Spec, String> {
        match which {
            Which::Own => {
                self.remember()?;
                let _held = self.lock()?;
                let saved = self.spec()?;
                let spec = change(saved.as_ref().unwrap_or(&which.default_spec()))?;
                if saved.as_ref() != Some(&spec) {
                    store::write_json(&self.spec_path(), &spec)?;
                }
                Ok(spec)
            }
            Which::Sidecar => self.change_record(|_, _, sidecar| {
                let spec = change(&sidecar.over(&which.default_spec()))?;
                *sidecar = Settings {
                    features: spec.features.clone(),
                    memory: Some(spec.memory.clone()),
                    nested: spec.nested.then_some(true),
                    runner: sidecar.runner.take(),
                    disks: spec.disks.clone(),
                    permissions: Vec::new(),
                };
                Ok(spec)
            }),
        }
    }

    /// The runner `which` of its threads' bottles are made on, unless a thread says otherwise; None:
    /// this machine, or for a sidecar none, and it can't be made without.
    pub fn runner_for(&self, which: Which) -> Result<Option<String>, String> {
        match which {
            Which::Own => self.runner(),
            Which::Sidecar => Ok(self.sidecar()?.runner),
        }
    }

    pub fn save_runner_for(&self, which: Which, runner: Option<&str>) -> Result<(), String> {
        let runner = runner.filter(|r| !r.is_empty()).map(String::from);
        self.change_record(|own, _, sidecar| {
            match which {
                Which::Own => *own = runner,
                Which::Sidecar => sidecar.runner = runner,
            }
            Ok(())
        })
    }

    /// The runner its threads' bottles are made on, unless a thread says otherwise; None: bottle's
    /// default.
    pub fn runner(&self) -> Result<Option<String>, String> {
        Ok(store::read_json(&self.record_path())?
            .and_then(|r| r.get("runner").and_then(Value::as_str).map(String::from)))
    }

    /// The other repos its threads work in too, from their next bottles on. What a thread has is its
    /// own record's to say (threads/others.rs).
    pub fn repos(&self) -> Result<Vec<OtherRepo>, String> {
        let record = store::read_json(&self.record_path())?;
        match record.and_then(|mut r| r.get_mut("repos").map(Value::take)) {
            None => Ok(Vec::new()),
            Some(repos) => serde_json::from_value(repos)
                .map_err(|e| format!("{}: {e}", self.record_path().display())),
        }
    }

    /// Its other repos, as `change` makes them of what they are once the repo's lock is held.
    pub fn update_repos(
        &self,
        change: impl FnOnce(Vec<OtherRepo>) -> Result<Vec<OtherRepo>, String>,
    ) -> Result<Vec<OtherRepo>, String> {
        self.change_record(|_, repos, _| {
            *repos = change(std::mem::take(repos))?;
            Ok(repos.clone())
        })
    }

    /// What its threads' sidecars have, over what a new one does, as its record keeps it.
    fn sidecar(&self) -> Result<Settings, String> {
        let record = store::read_json(&self.record_path())?;
        match record.and_then(|mut r| r.get_mut("sidecar").map(Value::take)) {
            None => Ok(Settings::default()),
            Some(sidecar) => serde_json::from_value(sidecar)
                .map_err(|e| format!("{}: {e}", self.record_path().display())),
        }
    }
}

#[derive(serde::Serialize)]
struct Record<'a> {
    name: &'a str,
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    runner: Option<&'a str>,
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    repos: &'a [OtherRepo],
    #[serde(skip_serializing_if = "is_default")]
    sidecar: &'a Settings,
}

fn is_default(sidecar: &&Settings) -> bool {
    **sidecar == Settings::default()
}

/// Another repo that a repo's threads work in too, as its settings have it.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct OtherRepo {
    pub name: String,
    /// Where it is on this machine.
    pub repo: PathBuf,
}

impl OtherRepo {
    /// Whether it's still there: it can have been moved or deleted, or be on a disk that isn't
    /// attached.
    pub fn is_there(&self) -> bool {
        is_there(&self.repo)
    }
}

/// Whether there's a repo with its toplevel at `path`.
pub fn is_there(path: &Path) -> bool {
    path.join(".git").exists()
}

pub fn path_hash(path: &Path) -> String {
    let digest = Sha256::digest(path.as_os_str().as_encoded_bytes());
    digest[..4].iter().map(|b| format!("{b:02x}")).collect()
}

/// A path bottle names a repo of its own by, rather than one of yours: the broker's identity (where
/// its vault once was).
pub fn owned_path(name: &str) -> PathBuf {
    crate::home().join(OWNED).join(name)
}

/// The repo the working directory (or `cwd`) is in.
pub fn current(cwd: Option<&Path>) -> Result<Repo, String> {
    let toplevel = git(&["rev-parse", "--show-toplevel"], cwd)
        .map(PathBuf::from)
        .map_err(|_| "not in a git repo; bottle works on the repo you're in".to_string())?;
    Ok(Repo::new(name(&toplevel)?, toplevel))
}

/// Every repo bottle has a directory for, wherever it's run.
pub fn known() -> Vec<Repo> {
    let home = crate::home();
    let mut records: Vec<PathBuf> = fs::read_dir(&home)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path().join("repo.json"))
        .filter(|p| p.is_file())
        .collect();
    records.sort();
    records
        .iter()
        .filter_map(|p| store::read_json(p).ok().flatten())
        .filter_map(|data| {
            Some(Repo::new(
                data.get("name")?.as_str()?,
                data.get("path")?.as_str()?,
            ))
        })
        .collect()
}

/// The repos REPO in REPO/THREAD may be, as a command names a thread of another repo than the one
/// it's run in: those of that name, or the one of that key, which tells two of one name apart. Not
/// the broker's, which has a command of its own.
pub fn named(given: &str) -> Vec<Repo> {
    known()
        .into_iter()
        .filter(|r| r.path != owned_path(BROKER))
        .filter(|r| r.name == given || r.key() == given)
        .collect()
}

/// The name bottle already knows the toplevel by, else the origin remote's repo name, else the
/// directory's, as something a bottle may be named after. It's the name in the repo's key, so every
/// Repo for a toplevel is made with it (see current), and a repo keeps the name it was first
/// remembered by. Adding or changing origin later would otherwise move it to a new, empty
/// directory and lose its threads.
pub fn name(toplevel: &Path) -> Result<String, String> {
    Ok(remembered_name(toplevel)?.unwrap_or_else(|| fresh_name(toplevel)))
}

/// The name of the record bottle has for the toplevel. Two records for one toplevel could only
/// have been made before the name was kept, and either may have threads, so bottle won't guess.
fn remembered_name(toplevel: &Path) -> Result<Option<String>, String> {
    let found: Vec<Repo> = known().into_iter().filter(|r| r.path == toplevel).collect();
    match found.as_slice() {
        [] => Ok(None),
        [repo] => Ok(Some(repo.name.clone())),
        _ => Err(format!(
            "bottle has more than one directory for {}, made under different names: {}. Keep the \
             one you want and move the others' threads into it, or delete them",
            toplevel.display(),
            found
                .iter()
                .map(|r| r.directory().display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

fn fresh_name(toplevel: &Path) -> String {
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
    // Runs of anything else, a '-'; then no '-', '.' or '_' at either end.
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
        return Err(format!("{} has no commits", repo.name));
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
    use serde_json::json;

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
            default_start(&Repo::new("empty", &empty)).unwrap_err(),
            "empty has no commits"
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
    fn a_repo_is_its_toplevel_named_after_origin_keyed_by_its_path() {
        let env = tempdir::isolated();
        let tmp = tempdir::Dir::new();
        let path = tempdir::repo(&tmp.path().join("project"));
        std::fs::create_dir(path.join("sub")).unwrap();
        let repo = current(Some(&path.join("sub"))).unwrap();
        assert_eq!(
            (repo.name.as_str(), repo.path.as_path()),
            ("project", path.as_path())
        );
        assert_eq!(repo.key(), format!("project-{}", path_hash(&path)));
        assert_eq!(repo.directory(), env.home().join(repo.key()));
        g(&[
            "-C",
            path.to_str().unwrap(),
            "remote",
            "add",
            "origin",
            "/srv/repos/odd name!.git",
        ]);
        assert_eq!(current(Some(&path)).unwrap().name, "odd-name");
        assert_eq!(
            current(Some(tmp.path())).unwrap_err(),
            "not in a git repo; bottle works on the repo you're in"
        );
        assert!(known().is_empty());
        repo.update_spec_for(Which::Own, |_| {
            Ok(Spec::of(json!({"features": [], "memory": "2G"})))
        })
        .unwrap();
        assert_eq!(known(), std::slice::from_ref(&repo));
        assert_eq!(
            repo.spec().unwrap().unwrap(),
            Spec::of(json!({"features": ["tools"], "memory": "2G"}))
        );
        assert_eq!(
            toplevel(&path.join("sub")).unwrap_err(),
            format!(
                "{}/sub is inside a git repo; give its root instead: {}",
                path.display(),
                path.display()
            )
        );
    }

    #[test]
    fn a_repo_keeps_its_name_when_origin_comes_later() {
        let _env = tempdir::isolated();
        let tmp = tempdir::Dir::new();
        let path = tempdir::repo(&tmp.path().join("video"));
        let first = current(Some(&path)).unwrap();
        assert_eq!(first.name, "video");
        first.remember().unwrap();
        fs::create_dir(first.directory().join("a-thread")).unwrap();
        g(&[
            "-C",
            path.to_str().unwrap(),
            "remote",
            "add",
            "origin",
            "git@github.com:example/home-videos.git",
        ]);
        assert_eq!(current(Some(&path)).unwrap(), first);
        assert_eq!(name(&path).unwrap(), "video");
        // A record made under origin's name before the name was kept: bottle won't guess.
        let second = Repo::new("home-videos", &path);
        second.remember().unwrap();
        assert_eq!(
            current(Some(&path)).unwrap_err(),
            format!(
                "bottle has more than one directory for {}, made under different names: {}, {}. \
                 Keep the one you want and move the others' threads into it, or delete them",
                path.display(),
                second.directory().display(),
                first.directory().display()
            )
        );
        // A repo bottle hasn't remembered is still named after origin.
        let other = tempdir::repo(&tmp.path().join("other"));
        g(&[
            "-C",
            other.to_str().unwrap(),
            "remote",
            "add",
            "origin",
            "/srv/git/tools.git",
        ]);
        assert_eq!(current(Some(&other)).unwrap().name, "tools");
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
    fn a_bottles_repo_is_named_after_origin_else_its_directory() {
        let _env = tempdir::isolated();
        let tmp = tempdir::Dir::new();
        let repo = tempdir::repo(&tmp.path().join("checkout"));
        g(&[
            "-C",
            repo.to_str().unwrap(),
            "remote",
            "add",
            "origin",
            "git@github.com:example/project.git",
        ]);
        assert_eq!(name(&repo).unwrap(), "project");
        assert_eq!(
            name(&tempdir::repo(&tmp.path().join("my-tool"))).unwrap(),
            "my-tool"
        );
        // A clone of a path ending in .. (as the end-to-end test's is): the name current() gives,
        // so a bottle's repo has the key its thread's has.
        let clone = tempdir::repo(&tmp.path().join("clone"));
        g(&[
            "-C",
            clone.to_str().unwrap(),
            "remote",
            "add",
            "origin",
            "/src/bottle/..",
        ]);
        assert_eq!(name(&clone).unwrap(), "repo");
        assert_eq!(current(Some(&clone)).unwrap().name, "repo");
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

    #[test]
    fn merging_features_replaces_options_in_place() {
        let s = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            merge_features(
                &s(&["tools", "jvm:version=17"]),
                &s(&["jvm:version=21", "claude"])
            ),
            s(&["tools", "jvm:version=21", "claude"])
        );
    }

    #[test]
    fn a_repos_spec_has_what_bottle_needs_and_nothing_of_a_bottles_own() {
        assert!(
            check_repo_spec(
                Spec::of(json!({"features": ["tools"], "memory": "2G"})),
                Which::Own
            )
            .is_ok()
        );
        assert_eq!(
            check_repo_spec(
                Spec::of(json!({"features": [], "memory": "2G"})),
                Which::Own
            )
            .unwrap_err(),
            "bottle's threads need the tools feature: shpool, which every thread's sessions run in"
        );
        assert!(
            check_repo_spec(
                Spec::of(json!({"features": [], "memory": "2G"})),
                Which::Sidecar
            )
            .is_ok()
        );
        // Permissions are for a thread's own bottle, and labels are bottle's to give.
        let with = |key: &str, value: Value| {
            let mut spec = json!({"features": ["tools"], "memory": "2G"});
            spec[key] = value;
            Spec::of(spec)
        };
        let permitted = with("permissions", json!(["message-any"]));
        assert!(check_repo_spec(permitted.clone(), Which::Own).is_ok());
        assert!(
            check_repo_spec(permitted, Which::Sidecar)
                .unwrap_err()
                .starts_with("a sidecar can't have permissions:")
        );
        assert!(
            check_repo_spec(with("labels", json!({"thread": "t"})), Which::Own)
                .unwrap_err()
                .starts_with("a repo's spec can't give labels:")
        );
    }
}
