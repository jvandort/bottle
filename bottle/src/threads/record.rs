//! A thread's record: its configuration (Thread, Settings), kept in its slot (see store.rs) with
//! its snapshot while it has one, and found again by name.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::git::succeeds;
use crate::lanes::Lane;
use crate::notes;
use crate::repos::{self, OtherRepo, Repo, Which};
use crate::snapshots;
use crate::specs::Spec;
use crate::store::{self, Content};

const RECORD: &str = "thread.json";

/// What a thread has that the repo's settings don't, or a sidecar has that a new one doesn't (its
/// base): features it adds or changes the options of (by name: one can't be taken away), disks it
/// adds or changes the size of (by path: the same, and its root's too), and its own memory, runner
/// and nested virtualization. What it doesn't say, it has as its base has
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
}

impl From<WrittenSettings> for Settings {
    fn from(written: WrittenSettings) -> Settings {
        Settings {
            features: written.features,
            memory: written.memory,
            runner: written.runner,
            nested: written.nested,
            disks: crate::specs::disks_of(written.disk, written.disks),
        }
    }
}

impl Settings {
    /// `base`, a spec, with these over it.
    pub fn over(&self, base: &Spec) -> Spec {
        let mut spec = base.clone();
        spec.features = repos::merge_features(&base.features, &self.features);
        if let Some(memory) = &self.memory {
            spec.memory = memory.clone();
        }
        if let Some(nested) = self.nested {
            spec.nested = nested;
        }
        spec.disks.extend(self.disks.clone());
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

/// A thread's configuration: written only by what changes it (new, configure, rename, a runner
/// given), never by using it. What its bottle is, and when it was last used, is the bottle's
/// record's (bottles.rs).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Thread {
    pub name: String,
    pub bottle: String,
    pub created: f64,
    /// The branch it started from, if one was asked for; None: the repo's default.
    pub base: Option<String>,
    /// The broker (see broker.rs), whose bottle is made bottle's way, not the repo's.
    pub broker: bool,
    /// What it has that the repo's settings don't, as a sidecar's are kept.
    pub settings: Settings,
    /// Its sidecar, if it has one: what that has that the repo's for them (Repo::spec_for) doesn't.
    pub sidecar: Option<Settings>,
    /// Where its bottles have its repo checked out: chosen as it's made, and kept (others::place), as
    /// Claude's conversation, its snapshot, and what its agent knows are all of that path. Unsaid,
    /// it's WORKSPACE itself, as every thread's was once.
    #[serde(default = "workspace", skip_serializing_if = "is_workspace")]
    pub workspace: String,
    /// Where they have its repo's shared notes checked out, chosen and kept the same way. Unsaid, it's
    /// notes::REPO_MOUNT itself.
    #[serde(default = "repo_notes", skip_serializing_if = "is_repo_notes")]
    pub repo_notes: String,
    /// The repos it works in beside its own, each since a bottle of it was made with it. Its own to
    /// say, not the repo's settings: a repo taken out of those is still one the thread has.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repos: Vec<WorkRepo>,
    /// The repos it was given of its own (`bottle configure THREAD --git`) that no bottle of it has
    /// yet. Its next bottle does, and they're among `repos` from then on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub coming: Vec<OtherRepo>,
    /// Set while it's archived (see archive.rs): out of reach by name, until it's unarchived.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived: Option<Archived>,
}

fn workspace() -> String {
    super::WORKSPACE.into()
}

fn is_workspace(path: &str) -> bool {
    path == super::WORKSPACE
}

fn repo_notes() -> String {
    notes::REPO_MOUNT.into()
}

fn is_repo_notes(path: &str) -> bool {
    path == notes::REPO_MOUNT
}

/// A repo a thread works in beside its own.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkRepo {
    /// Where its bottle has it checked out, kept as the thread's own is: `/workspace/app`.
    pub path: String,
    /// Where it is on this machine.
    pub repo: PathBuf,
    /// Where its bottle has the repo's shared notes: `/repo-notes/app`.
    pub notes: String,
}

impl WorkRepo {
    /// Its name, as the settings of the thread's repo have it.
    pub fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or_default()
    }

    /// Whether it's still there (repos::is_there).
    pub fn is_there(&self) -> bool {
        repos::is_there(&self.repo)
    }
}

/// What archiving a thread put away, to give back when it's unarchived.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Archived {
    /// When, in seconds since the epoch.
    pub when: f64,
    /// Your branches that tracked its remote, and the branch of it each tracked (its `merge`), as
    /// removing the remote forgets.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tracking: Vec<(String, String)>,
    /// The same of each other repo it works in that has any, by where the repo is.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub elsewhere: Vec<(PathBuf, Vec<(String, String)>)>,
}

impl Thread {
    pub fn sidecar_bottle(&self) -> String {
        format!("{}-sidecar", self.bottle)
    }
}

/// A thread's name: lowercase letters and digits, in words joined by '-'.
pub fn is_name(name: &str) -> bool {
    !name.is_empty()
        && name.split('-').all(|w| {
            !w.is_empty()
                && w.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        })
}

pub(super) fn directory(repo: &Repo, name: &str) -> PathBuf {
    repo.directory().join(name)
}

/// Whether there's a thread of the name: not an archived one, which nothing reaches by name.
pub fn exists(repo: &Repo, name: &str) -> bool {
    recorded(repo, name).is_some_and(|t| t.archived.is_none())
}

/// The thread of the name, archived or not; None if there's none.
pub(super) fn recorded(repo: &Repo, name: &str) -> Option<Thread> {
    let slot = store::current_slot(&directory(repo, name)).filter(|_| is_name(name))?;
    read(&slot).ok()
}

/// The repo of the thread REPO/`name`, `given` its REPO (see repos::named). Of several with the
/// name, it's the one that has such a thread, if only one does.
pub fn repo_of(given: &str, name: &str) -> Result<Repo, String> {
    let mut found = repos::named(given);
    let has = |r: &Repo| store::current_slot(&directory(r, name)).is_some();
    if is_name(name) && found.iter().filter(|r| has(r)).count() == 1 {
        found.retain(has);
    }
    match found.as_slice() {
        [repo] => Ok(repo.clone()),
        [] => Err(format!(
            "bottle knows no repo named {}; `bottle repo ls` lists those it does",
            crate::quoted(given)
        )),
        _ => Err(format!(
            "more than one repo is named {}; say which by its key: {}",
            crate::quoted(given),
            found
                .iter()
                .map(|r| format!("{}/{name} ({})", r.key(), r.path.display()))
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// Why `name` can't be a new thread's, if there's a thread of it already: archived or not.
pub(super) fn taken(repo: &Repo, name: &str) -> Option<String> {
    store::current_slot(&directory(repo, name))?;
    Some(match recorded(repo, name) {
        Some(Thread {
            archived: Some(_), ..
        }) => {
            format!("there's an archived thread {name}: `bottle unarchive {name}` brings it back")
        }
        _ => format!("thread {name} already exists"),
    })
}

pub(super) fn read(slot: &Path) -> Result<Thread, String> {
    let path = slot.join(RECORD);
    let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
}

pub fn load(repo: &Repo, name: &str) -> Result<Thread, String> {
    let thread = load_any(repo, name)?;
    if thread.archived.is_some() {
        return Err(format!(
            "thread {name} is archived; `bottle unarchive {name}` brings it back"
        ));
    }
    Ok(thread)
}

/// The thread of the name, archived or not, for what's done to an archived thread too (deleting
/// it); an error naming the repo's threads, and its archived ones, if there's none.
pub fn load_any(repo: &Repo, name: &str) -> Result<Thread, String> {
    let slot = if is_name(name) {
        store::current_slot(&directory(repo, name))
    } else {
        None
    };
    let Some(slot) = slot else {
        let names =
            |threads: Vec<Thread>| -> Vec<String> { threads.into_iter().map(|t| t.name).collect() };
        let known = names(all(repo)?);
        let archived = names(archived(repo)?);
        let mut listed = if known.is_empty() {
            "none".to_string()
        } else {
            known.join(", ")
        };
        if !archived.is_empty() {
            listed.push_str(&format!("; archived: {}", archived.join(", ")));
        }
        return Err(format!(
            "no thread named {} in {} (threads: {listed})",
            crate::quoted(name),
            repo.path.display(),
        ));
    };
    read(&slot)
}

/// Of `names`, those of other repos' threads (`<repo key>/<thread>`, lanes::Lane::of_repos) that
/// there are, archived or not. One is there if its repo has it or `repo` still has the remote for
/// its lane, which goes with the thread: either will do, since a repo that was moved can't be asked.
pub fn of_other_repos<'a>(repo: &Repo, names: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let there = |name: &str| {
        let Some((key, thread)) = name.split_once('/') else {
            return false;
        };
        let remote = Lane::of_repos(key, thread).remote().to_string();
        // Whether there's a record, not whether it can be read: one that can't is still there.
        succeeds(
            &["config", "--get", &format!("remote.{remote}.url")],
            Some(&repo.path),
        ) || (is_name(thread)
            && repos::known()
                .iter()
                .any(|r| r.key() == key && store::current_slot(&directory(r, thread)).is_some()))
    };
    names
        .into_iter()
        .filter(|name| there(name))
        .map(String::from)
        .collect()
}

/// The repo's threads, by name: not the archived ones.
pub fn all(repo: &Repo) -> Result<Vec<Thread>, String> {
    Ok(every(repo)?
        .into_iter()
        .filter(|t| t.archived.is_none())
        .collect())
}

/// The repo's archived threads, by name.
pub fn archived(repo: &Repo) -> Result<Vec<Thread>, String> {
    Ok(every(repo)?
        .into_iter()
        .filter(|t| t.archived.is_some())
        .collect())
}

/// Every thread of the repo's, archived or not, by name.
pub(super) fn every(repo: &Repo) -> Result<Vec<Thread>, String> {
    let mut threads = Vec::new();
    for entry in fs::read_dir(repo.directory())
        .into_iter()
        .flatten()
        .flatten()
    {
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        if let Some(slot) = store::current_slot(&entry.path())
            && slot.join(RECORD).exists()
        {
            threads.push(read(&slot)?);
        }
    }
    threads.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(threads)
}

pub(super) fn save(
    repo: &Repo,
    thread: &Thread,
    files: Vec<(&str, Content)>,
) -> Result<(), String> {
    let record = store::json(thread).into_bytes();
    let mut all = vec![(RECORD, Content::Bytes(record))];
    all.extend(files);
    store::write_slot(&directory(repo, &thread.name), all).map(|_| ())
}

/// The bytes the thread's snapshot takes up; None if it has none.
pub fn snapshot_size(repo: &Repo, thread: &Thread) -> Option<u64> {
    // A slot is the record and the snapshot: each checkout's archive, Claude's, and the work found
    // as it was paused.
    let slot = snapshot(repo, thread)?;
    Some(
        fs::read_dir(&slot)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.file_name() != RECORD)
            .filter_map(|entry| entry.metadata().ok())
            .filter(|m| m.is_file())
            .map(|m| m.len())
            .sum(),
    )
}

/// When the thread's snapshot was taken (its Claude archive written, the last of it); None if it
/// has none.
pub fn snapshot_taken(repo: &Repo, thread: &Thread) -> Option<f64> {
    let written = fs::metadata(snapshot(repo, thread)?.join(snapshots::CLAUDE_ARCHIVE))
        .and_then(|m| m.modified())
        .ok()?;
    Some(
        written
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_secs_f64(),
    )
}

/// The slot holding the thread's snapshot, if it has one: every snapshot has Claude's archive.
pub(super) fn snapshot(repo: &Repo, thread: &Thread) -> Option<PathBuf> {
    store::current_slot(&directory(repo, &thread.name))
        .filter(|slot| slot.join(snapshots::CLAUDE_ARCHIVE).exists())
}

/// Where the thread's notes are kept: in its directory, so a rename takes them along.
pub fn notes_dir(repo: &Repo, name: &str) -> PathBuf {
    directory(repo, name).join("notes")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn names_are_kebab_case() {
        assert!(is_name("fix-it") && is_name("a1") && is_name("x-2-y"));
        assert!(
            !is_name("")
                && !is_name("Fix")
                && !is_name("-x")
                && !is_name("x-")
                && !is_name("a--b")
                && !is_name("a_b")
        );
    }

    #[test]
    fn a_record_reads_back() {
        let thread = Thread {
            name: "t".into(),
            bottle: "r-t".into(),
            created: 1.5,
            base: None,
            broker: false,
            settings: Settings {
                memory: Some("8G".into()),
                features: vec!["jvm:version=21".into()],
                ..Settings::default()
            },
            sidecar: Some(Settings {
                runner: Some("box".into()),
                memory: Some("32G".into()),
                ..Settings::default()
            }),
            workspace: "/workspace/r".into(),
            repo_notes: "/repo-notes/r".into(),
            repos: vec![WorkRepo {
                notes: "/repo-notes/app".into(),
                path: "/workspace/app".into(),
                repo: "/src/app".into(),
            }],
            coming: vec![OtherRepo {
                name: "lib".into(),
                repo: "/src/lib".into(),
            }],
            archived: Some(Archived {
                when: 2.5,
                tracking: vec![("mine".into(), "refs/heads/genie/t-1".into())],
                elsewhere: vec![(
                    "/src/app".into(),
                    vec![("ours".into(), "refs/heads/genie/t-2".into())],
                )],
            }),
        };
        assert_eq!(
            serde_json::from_str::<Thread>(&store::json(&thread)).unwrap(),
            thread
        );
    }

    #[test]
    fn a_record_from_before_threads_had_paths_and_other_repos_reads_and_is_written_as_it_was() {
        let old = json!({
            "name": "t", "bottle": "r-t", "created": 1.5, "base": null, "broker": false,
            "settings": {}, "sidecar": null,
        });
        let thread: Thread = serde_json::from_value(old.clone()).unwrap();
        assert!(thread.repos.is_empty());
        assert_eq!(thread.workspace, "/workspace");
        assert_eq!(thread.repo_notes, "/repo-notes");
        assert_eq!(serde_json::to_value(&thread).unwrap(), old);
    }

    #[test]
    fn settings_go_over_their_base_feature_by_feature() {
        let base = Spec::of(
            json!({"features": ["tools", "jvm:version=17"], "memory": "2G", "disk": "50G"}),
        );
        let settings = Settings {
            features: vec!["jvm:version=21".into(), "python".into()],
            memory: Some("16G".into()),
            ..Settings::default()
        };
        assert_eq!(
            settings.over(&base),
            Spec::of(
                json!({"features": ["tools", "jvm:version=21", "python"], "memory": "16G", "disk": "50G"})
            )
        );
        assert_eq!(Settings::default().over(&base), base);
        // A thread's own root, as any disk of its own, goes over the repo's.
        let settings = Settings {
            disks: BTreeMap::from([("/".into(), "80G".into()), ("/data".into(), "5G".into())]),
            ..Settings::default()
        };
        assert_eq!(
            settings.over(&base).disks,
            BTreeMap::from([("/".into(), "80G".into()), ("/data".into(), "5G".into())])
        );
    }

    #[test]
    fn settings_from_before_disks_were_one_thing_say_them_in_disks() {
        let old = json!({"memory": "4G", "disk": "50G", "disks": {"/data": "5G"}});
        let settings: Settings = serde_json::from_value(old).unwrap();
        assert_eq!(
            settings.disks,
            BTreeMap::from([("/".into(), "50G".into()), ("/data".into(), "5G".into())])
        );
        assert_eq!(
            serde_json::to_value(&settings).unwrap(),
            json!({"memory": "4G", "disks": {"/": "50G", "/data": "5G"}})
        );
    }
}
