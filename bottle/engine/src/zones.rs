//! Zones: a directory of yours with threads, and what bottle keeps for them: their settings, the notes
//! they share, and the threads themselves.
//!
//! Each repo bottle is used in is one, and there's no making it: the first bottle command in the repo
//! gives it a directory, ~/.bottle/<key>/. The key is the zone's name and a hash of its path,
//! `<name>-<hash>`: readable, and two zones with the same name never collide. The path is the repo's
//! toplevel as `git rev-parse --show-toplevel` gives it, which on macOS resolves symlinks and has the
//! casing that's on disk, so however the directory is typed, the key is the same. Moving a zone's
//! directory orphans what bottle knows about it; that's for later.
//!
//! A zone isn't its repo, though it's at the repo's directory: what git has there is the repo's
//! (repos.rs, Zone::repo), and the broker's zone has none.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::git::git;
use crate::lock::{Held, Lock};
use crate::repos::{self, Repo};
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
pub fn check_zone_spec(spec: Spec, which: Which) -> Result<Spec, String> {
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
    pub fn spec(&self, zone: &Zone, which: Which) -> Result<Spec, String> {
        Ok(self.over(&zone.spec_for(which)?))
    }

    /// Where a thread's bottle, or its sidecar, is made: its own runner, else the repo's
    /// (Zone::runner_for says what None is).
    pub fn runner(&self, zone: &Zone, which: Which) -> Result<Option<String>, String> {
        match &self.runner {
            Some(runner) => Ok(Some(runner.clone())),
            None => zone.runner_for(which),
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
pub struct Zone {
    pub name: String,
    pub path: PathBuf,
}

impl Zone {
    pub fn new(name: impl Into<String>, path: impl Into<PathBuf>) -> Zone {
        Zone {
            name: name.into(),
            path: path.into(),
        }
    }

    pub fn key(&self) -> String {
        repos::key(&self.name, &self.path)
    }

    /// The repo at its directory, which its threads work in; None for the broker's, which has none.
    pub fn repo(&self) -> Option<Repo> {
        (self.path != owned_path(BROKER)).then(|| Repo::new(&self.name, &self.path))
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
        repos::is_there(&self.repo)
    }
}

/// A path bottle names a repo of its own by, rather than one of yours: the broker's identity (where
/// its vault once was).
pub fn owned_path(name: &str) -> PathBuf {
    crate::home().join(OWNED).join(name)
}

/// The repo the working directory (or `cwd`) is in.
pub fn current(cwd: Option<&Path>) -> Result<Zone, String> {
    let toplevel = git(&["rev-parse", "--show-toplevel"], cwd)
        .map(PathBuf::from)
        .map_err(|_| "not in a git repo; bottle works on the repo you're in".to_string())?;
    Ok(Zone::new(name(&toplevel)?, toplevel))
}

/// Every repo bottle has a directory for, wherever it's run.
pub fn known() -> Vec<Zone> {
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
            Some(Zone::new(
                data.get("name")?.as_str()?,
                data.get("path")?.as_str()?,
            ))
        })
        .collect()
}

/// The repos REPO in REPO/THREAD may be, as a command names a thread of another repo than the one
/// it's run in: those of that name, or the one of that key, which tells two of one name apart. Not
/// the broker's, which has a command of its own.
pub fn named(given: &str) -> Vec<Zone> {
    known()
        .into_iter()
        .filter(|r| r.path != owned_path(BROKER))
        .filter(|r| r.name == given || r.key() == given)
        .collect()
}

/// The name bottle already knows the toplevel by, else the origin remote's repo name, else the
/// directory's, as something a bottle may be named after. It's the name in the repo's key, so every
/// Zone for a toplevel is made with it (see current), and a repo keeps the name it was first
/// remembered by. Adding or changing origin later would otherwise move it to a new, empty
/// directory and lose its threads.
pub fn name(toplevel: &Path) -> Result<String, String> {
    Ok(remembered_name(toplevel)?.unwrap_or_else(|| repos::fresh_name(toplevel)))
}

/// The name of the record bottle has for the toplevel. Two records for one toplevel could only
/// have been made before the name was kept, and either may have threads, so bottle won't guess.
fn remembered_name(toplevel: &Path) -> Result<Option<String>, String> {
    let found: Vec<Zone> = known().into_iter().filter(|r| r.path == toplevel).collect();
    match found.as_slice() {
        [] => Ok(None),
        [zone] => Ok(Some(zone.name.clone())),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tempdir::{self, git as g};
    use serde_json::json;

    #[test]
    fn a_repo_is_its_toplevel_named_after_origin_keyed_by_its_path() {
        let env = tempdir::isolated();
        let tmp = tempdir::Dir::new();
        let path = tempdir::repo(&tmp.path().join("project"));
        std::fs::create_dir(path.join("sub")).unwrap();
        let zone = current(Some(&path.join("sub"))).unwrap();
        assert_eq!(
            (zone.name.as_str(), zone.path.as_path()),
            ("project", path.as_path())
        );
        assert_eq!(zone.key(), format!("project-{}", repos::path_hash(&path)));
        assert_eq!(zone.directory(), env.home().join(zone.key()));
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
        zone.update_spec_for(Which::Own, |_| {
            Ok(Spec::of(json!({"features": [], "memory": "2G"})))
        })
        .unwrap();
        assert_eq!(known(), std::slice::from_ref(&zone));
        assert_eq!(
            zone.spec().unwrap().unwrap(),
            Spec::of(json!({"features": ["tools"], "memory": "2G"}))
        );
        assert_eq!(
            repos::toplevel(&path.join("sub")).unwrap_err(),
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
        let second = Zone::new("home-videos", &path);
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
            check_zone_spec(
                Spec::of(json!({"features": ["tools"], "memory": "2G"})),
                Which::Own
            )
            .is_ok()
        );
        assert_eq!(
            check_zone_spec(
                Spec::of(json!({"features": [], "memory": "2G"})),
                Which::Own
            )
            .unwrap_err(),
            "bottle's threads need the tools feature: shpool, which every thread's sessions run in"
        );
        assert!(
            check_zone_spec(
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
        assert!(check_zone_spec(permitted.clone(), Which::Own).is_ok());
        assert!(
            check_zone_spec(permitted, Which::Sidecar)
                .unwrap_err()
                .starts_with("a sidecar can't have permissions:")
        );
        assert!(
            check_zone_spec(with("labels", json!({"thread": "t"})), Which::Own)
                .unwrap_err()
                .starts_with("a repo's spec can't give labels:")
        );
    }
}
