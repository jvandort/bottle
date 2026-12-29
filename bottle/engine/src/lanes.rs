//! Lanes: how a thread's commits travel between its bottle and the user's repo.
//!
//! A thread's lane is two git namespaces in the user's repo: `<thread>-out`, which the agent writes
//! and the user reads, and `<thread>-in`, the reverse. Each has one writer, so neither side's push is
//! ever refused for what the other did, and conflicts are always the agent's to merge.
//!
//! The bottle is served them as two remotes, each fetching what it pushes, so git behaves as git:
//! `agent`, the out lane, which it pushes to and sees its own pushes in; and `user`, the in lane,
//! read-only, where what the user hands over arrives. The user's repo gets them as one remote,
//! `bottle/<thread>`, which bottle owns: fetching reads the agent's lane, pushing hands over into the
//! user's. So a thread's branches can be fetched whether or not it has a bottle right now.
//!
//! A branch the user deletes from the remote (`git push bottle/<thread> :refs/heads/<branch>`, as
//! `curate integrate` does, `remote.<name>.curateDelete` saying to) is deleted from the agent's lane
//! too, by the remote's receive-pack hook (this program's `hook lane-pre-receive`, by pushes.rs):
//! if it's still what the user last fetched of it, and the push is refused if not.
//! Nothing else deletes from the out lane.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::git::{Git, git, git_input, succeeds};
use crate::task::Task;

pub const OUT: &str = "out";
pub const IN: &str = "in";
pub const REMOTE_PREFIX: &str = "bottle/";

pub fn namespace(thread: &str, direction: &str) -> String {
    format!("{thread}-{direction}")
}

/// Where a lane's branch's versions are, each `<prefix><n>` from 1: what it was before each push
/// that rewrote or deleted it (pushes.rs keeps them), outside refs/heads, so no fetch of the lane
/// sees them. They go when the branch is deleted for good: by you (D), or by curate's integrate.
pub fn versions_prefix(namespace: &str, branch: &str) -> String {
    format!("refs/namespaces/{namespace}/refs/versions/{branch}/")
}

pub fn remote_name(thread: &str) -> String {
    format!("{REMOTE_PREFIX}{thread}")
}

/// A lane in a repo: its two namespaces, `<prefix>-out` and `<prefix>-in`, and your remote for
/// them. A thread's lane in its own repo is by its name (`fix-it`, `bottle/fix-it`); in a store
/// every repo's threads share, by its repo's key too (`<key>-fix-it`, `bottle/<key>/fix-it`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Lane {
    prefix: String,
    remote: String,
}

impl Lane {
    /// The thread's lane, by its name alone.
    pub fn of(thread: &str) -> Lane {
        Lane {
            prefix: thread.into(),
            remote: remote_name(thread),
        }
    }

    /// The lane of thread `thread` of the repo whose key is `key`.
    pub fn of_repos(key: &str, thread: &str) -> Lane {
        Lane {
            prefix: format!("{key}-{thread}"),
            remote: remote_name(&format!("{key}/{thread}")),
        }
    }

    /// The namespace the agent writes and you read.
    pub fn out(&self) -> String {
        namespace(&self.prefix, OUT)
    }

    /// The namespace you write and the agent reads.
    pub fn in_(&self) -> String {
        namespace(&self.prefix, IN)
    }

    /// Your remote for it.
    pub fn remote(&self) -> &str {
        &self.remote
    }

    /// Whose it is, as what tracks its remote says (remnants::Of): `fix-it`, or `<key>/fix-it`.
    pub fn name(&self) -> &str {
        self.remote
            .strip_prefix(REMOTE_PREFIX)
            .unwrap_or(&self.remote)
    }

    /// The ref of its branch `branch`, in the `direction` lane (OUT or IN).
    pub fn head(&self, direction: &str, branch: &str) -> String {
        format!(
            "refs/namespaces/{}/refs/heads/{branch}",
            namespace(&self.prefix, direction)
        )
    }

    /// Your fetched copy of its branch `branch`: refs/remotes/bottle/fix-it/<branch>.
    pub fn fetched(&self, branch: &str) -> String {
        format!("refs/remotes/{}/{branch}", self.remote)
    }

    /// Whether your branch `local` (its short name), tracking `upstream` (a full refname, or
    /// empty), is your own of its branch `branch`: tracking your fetched copy of it, or of its
    /// name and tracking nothing else (your release, tracking origin's, isn't, whatever a lane
    /// has). One at its head goes with it, as `D` deletes it (remnants.rs has the same rule), and
    /// isn't counted as keeping what it holds. Not main, say, that's only where it is.
    pub fn yours_of(&self, branch: &str, local: &str, upstream: &str) -> bool {
        upstream == self.fetched(branch) || (local == branch && upstream.is_empty())
    }

    /// What a bottle is served of it, as host.Remote specs: `agent`, the out lane, which it
    /// pushes to and fetches; and `user`, the in lane, read-only.
    pub fn bottle_remotes(&self) -> Vec<String> {
        let (out, in_) = (self.out(), self.in_());
        vec![
            format!("agent:fetch=ns/{out},push=ns/{out}"),
            format!("user:fetch=ns/{in_}"),
        ]
    }

    /// Make your remote for it in `repo` (register_remote).
    pub fn register(&self, repo: &Path) -> Result<(), String> {
        register_remote(repo, &self.remote, &self.out(), &self.in_())
    }

    /// Remove it from `repo`: both namespaces' refs, and the remote with what it fetched. Gone
    /// already is fine. It's for `task`, whose undoing it may be.
    pub fn forget(&self, task: &Task, repo: &Path) -> Result<(), String> {
        let git = crate::git::of(task);
        let mut refs: Vec<String> = self
            .branches_by(git, repo, OUT, true)?
            .into_keys()
            .chain(self.branches_by(git, repo, IN, true)?.into_keys())
            .collect();
        refs.sort();
        if !refs.is_empty() {
            let input: String = refs.iter().map(|r| format!("delete {r}\n")).collect();
            git.input(&["update-ref", "--stdin"], repo, &input)?;
        }
        let url = format!("remote.{}.url", self.remote);
        if git.git(&["config", "--get", &url], Some(repo)).is_ok() {
            git.git(&["remote", "remove", &self.remote], Some(repo))?;
        }
        Ok(())
    }

    /// Move it, in `repo`, to `new`: both namespaces' refs, and the remote.
    ///
    /// One update-ref transaction moves every lane ref, so a failure moves none. `git remote
    /// rename` takes the remote's fetched branches along, and the upstream of every branch of
    /// yours that tracked one; registering again then points its uploadpack and receivepack at the
    /// new namespaces.
    pub fn rename(&self, repo: &Path, new: &Lane) -> Result<(), String> {
        let mut moves = String::new();
        for direction in [OUT, IN] {
            let old_prefix = format!("refs/namespaces/{}/", namespace(&self.prefix, direction));
            let new_prefix = format!("refs/namespaces/{}/", namespace(&new.prefix, direction));
            for (r, commit) in self.branches(repo, direction, true)? {
                let rest = r.strip_prefix(&old_prefix).unwrap_or(&r);
                moves += &format!("create {new_prefix}{rest} {commit}\ndelete {r} {commit}\n");
            }
        }
        if !moves.is_empty() {
            git_input(
                &["update-ref", "--stdin"],
                repo,
                &format!("start\n{moves}commit\n"),
            )?;
        }
        if succeeds(
            &["config", "--get", &format!("remote.{}.url", self.remote)],
            Some(repo),
        ) {
            git(&["remote", "rename", &self.remote, &new.remote], Some(repo))?;
        }
        new.register(repo)
    }

    /// Its branches in `repo`, in the `direction` lane (OUT or IN), name to commit; or, with
    /// `full`, all its refs, its branches' versions among them, whole ref to commit.
    pub fn branches(
        &self,
        repo: &Path,
        direction: &str,
        full: bool,
    ) -> Result<BTreeMap<String, String>, String> {
        self.branches_by(crate::git::ANY, repo, direction, full)
    }

    fn branches_by(
        &self,
        git: Git,
        repo: &Path,
        direction: &str,
        full: bool,
    ) -> Result<BTreeMap<String, String>, String> {
        let prefix = format!("refs/namespaces/{}/", namespace(&self.prefix, direction));
        let out = git.git(
            &["for-each-ref", "--format=%(objectname) %(refname)", &prefix],
            Some(repo),
        )?;
        let heads = format!("{prefix}refs/heads/");
        Ok(out
            .lines()
            .filter_map(|line| line.split_once(' '))
            .filter_map(|(commit, r)| {
                let name = match full {
                    true => r,
                    false => r.strip_prefix(&heads)?,
                };
                Some((name.to_string(), commit.to_string()))
            })
            .collect())
    }

    /// The versions of the agent's branches in `repo`: each branch's, by number, oldest first, with
    /// its commit.
    pub fn versions(&self, repo: &Path) -> Result<BTreeMap<String, Vec<(u64, String)>>, String> {
        let lane = format!("refs/namespaces/{}/refs/versions/", self.out());
        let out = git(
            &["for-each-ref", "--format=%(objectname) %(refname)", &lane],
            Some(repo),
        )?;
        let mut found: BTreeMap<String, Vec<(u64, String)>> = BTreeMap::new();
        for (commit, name) in out.lines().filter_map(|l| l.split_once(' ')) {
            let Some((branch, n)) = name.strip_prefix(&lane).and_then(|r| r.rsplit_once('/'))
            else {
                continue;
            };
            let Ok(n) = n.parse() else { continue };
            found
                .entry(branch.into())
                .or_default()
                .push((n, commit.into()));
        }
        for versions in found.values_mut() {
            versions.sort();
        }
        Ok(found)
    }

    /// Its out lane's branches in `repo` with commits that aren't on your branches or origin's.
    /// Reachability, not existence: the lane's objects are in the repo either way, and go at its
    /// next gc once the lane is deleted.
    pub fn unintegrated(&self, repo: &Path) -> Result<Vec<String>, String> {
        let mut result = Vec::new();
        for (branch, commit) in self.branches(repo, OUT, false)? {
            if !git(
                &[
                    "rev-list",
                    "-n1",
                    &commit,
                    "--not",
                    "--branches",
                    "--remotes=origin",
                ],
                Some(repo),
            )?
            .is_empty()
            {
                result.push(branch);
            }
        }
        Ok(result)
    }

    /// Of a bottle's own branch tips (name to commit), those with commits neither its out lane
    /// in `repo` nor you have.
    pub fn unsaved(
        &self,
        repo: &Path,
        tips: &BTreeMap<String, String>,
    ) -> Result<Vec<String>, String> {
        let mut lane: Vec<String> = self.branches(repo, OUT, false)?.into_values().collect();
        lane.sort();
        lane.dedup();
        let mut result = Vec::new();
        for (name, commit) in tips {
            let missing = !succeeds(
                &["cat-file", "-e", &format!("{commit}^{{commit}}")],
                Some(repo),
            );
            let unreached = || -> Result<bool, String> {
                let mut args = vec![
                    "rev-list",
                    "-n1",
                    commit.as_str(),
                    "--not",
                    "--branches",
                    "--remotes=origin",
                ];
                args.extend(lane.iter().map(String::as_str));
                Ok(!git(&args, Some(repo))?.is_empty())
            };
            if missing || unreached()? {
                result.push(name.clone());
            }
        }
        Ok(result)
    }
}

/// A lane, and the repo it's in: where a thread's branches are, in its own repo or another's.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Place {
    pub repo: PathBuf,
    pub lane: Lane,
}

/// The threads of other repos with a lane in `repo`, by your remotes for them: each one's repo's key,
/// and its name. Not archived ones, whose remotes are put away.
pub fn of_other_repos(repo: &Path) -> Vec<(String, String)> {
    let remotes = git(
        &["config", "--get-regexp", r"^remote\.bottle/.*/.*\.url$"],
        Some(repo),
    )
    .unwrap_or_default();
    let mut threads: Vec<(String, String)> = remotes
        .lines()
        .filter_map(|line| {
            let remote = line.split(' ').next()?.strip_prefix("remote.")?;
            let name = remote.strip_suffix(".url")?.strip_prefix(REMOTE_PREFIX)?;
            let (key, thread) = name.split_once('/')?;
            Some((key.into(), thread.into()))
        })
        .collect();
    threads.sort();
    threads
}

/// The lane remote's hooks: in bottle's home, scripts that run this program (`hook
/// lane-pre-receive`), written once a process (bottle may have moved since), and again if they've
/// gone.
fn hooks() -> Result<PathBuf, String> {
    static WRITTEN: Mutex<Option<PathBuf>> = Mutex::new(None);
    let dir = crate::home().join("hooks").join("lane");
    let mut written = WRITTEN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if written.as_ref() == Some(&dir) && dir.join("pre-receive").exists() {
        return Ok(dir);
    }
    crate::git_hooks::write(&dir, &[("pre-receive", "lane-pre-receive")])
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    *written = Some(dir.clone());
    Ok(dir)
}

/// Make `name` a lane remote of the repo: fetch reads namespace `out`, push writes `in_`.
///
/// One remote, two namespaces. `uploadpack` and `receivepack` name the command git runs on the
/// remote side, so pointing them at different namespaces means `git fetch` reads what the bottle
/// wrote and `git push` writes what it reads. Registering again repairs a remote that was edited.
pub fn register_remote(repo: &Path, name: &str, out: &str, in_: &str) -> Result<(), String> {
    let hooks = hooks()?;
    let settings = [
        ("url", repo.to_string_lossy().into_owned()),
        ("fetch", format!("+refs/heads/*:refs/remotes/{name}/*")),
        ("uploadpack", format!("git --namespace={out} upload-pack")),
        // The user's own lane, so no restrictions: rewriting what they haven't handed over yet is
        // theirs to do. Its hook takes a delete through to the agent's lane, which is why curate
        // deletes there; the -c settings reach it, saying where that is.
        (
            "receivepack",
            format!(
                "git -c core.hooksPath={} -c bottle.remote={name} -c bottle.out={out} \
                 -c receive.denyCurrentBranch=ignore --namespace={in_} receive-pack",
                crate::shell::quote(&hooks.to_string_lossy())
            ),
        ),
        ("curateDelete", "true".into()),
    ];
    let settings = settings.map(|(key, value)| (format!("remote.{name}.{key}"), value));
    crate::git::configure(repo, &settings)
}

/// The repo's branches and every lane's refs, read once for all the lanes they're asked of:
/// (commit, refname, upstream, empty if none).
pub struct Refs(Vec<(String, String, String)>);

impl Refs {
    pub fn read(repo: &Path) -> Result<Refs, String> {
        let out = git(
            &[
                "for-each-ref",
                "--format=%(objectname) %(refname) %(upstream)",
                "refs/heads/",
                "refs/namespaces/",
            ],
            Some(repo),
        )?;
        Ok(Refs(
            out.lines()
                .filter_map(|l| {
                    let mut words = l.splitn(3, ' ');
                    let (c, r) = (words.next()?, words.next()?);
                    Some((c.into(), r.into(), words.next().unwrap_or("").into()))
                })
                .collect(),
        ))
    }

    /// The walk for the disk size of what only `lane` holds: what its two namespaces have and no
    /// other ref of the repo does, your fetched copies of them and your own branches of them at
    /// their heads (yours_of) aside. What deleting it, and those, would free, at the next gc.
    pub fn walk(&self, repo: &Path, lane: &Lane) -> crate::sizes::Walk {
        let lanes = [lane.out(), lane.in_()].map(|ns| format!("refs/namespaces/{ns}/"));
        // Its branches' heads: (commit, branch).
        let heads: Vec<(&str, &str)> = self
            .0
            .iter()
            .filter_map(|(c, r, _)| {
                let rest = lanes.iter().find_map(|l| r.strip_prefix(l.as_str()))?;
                Some((c.as_str(), rest.strip_prefix("refs/heads/").unwrap_or(rest)))
            })
            .collect();
        let mut excluded: Vec<String> = lanes.iter().map(|l| format!("{l}*")).collect();
        excluded.push(lane.fetched("*"));
        excluded.extend(
            self.0
                .iter()
                .filter(|(c, r, upstream)| {
                    let Some(local) = r.strip_prefix("refs/heads/") else {
                        return false;
                    };
                    heads
                        .iter()
                        .any(|(head, branch)| head == c && lane.yours_of(branch, local, upstream))
                })
                .map(|(_, r, _)| r.clone()),
        );
        crate::sizes::Walk::Git {
            repo: repo.to_path_buf(),
            revs: lanes.map(|l| format!("--glob={l}")).to_vec(),
            excluded,
        }
    }

    /// Every lane's branches, by thread.
    pub fn lanes(&self) -> BTreeMap<String, Vec<String>> {
        let mut lanes: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (_, r, _) in &self.0 {
            let Some((ns, rest)) = r
                .strip_prefix("refs/namespaces/")
                .and_then(|r| r.split_once("/refs/heads/"))
            else {
                continue;
            };
            let Some(thread) = ns.strip_suffix("-out").or(ns.strip_suffix("-in")) else {
                continue;
            };
            let branches = lanes.entry(thread.into()).or_default();
            if !branches.iter().any(|b| b == rest) {
                branches.push(rest.into());
            }
        }
        lanes
    }

    /// The threads with a lane here, by name.
    #[cfg(test)]
    pub fn threads(&self) -> Vec<String> {
        let mut threads: Vec<String> = self
            .0
            .iter()
            .filter_map(|(_, r, _)| r.strip_prefix("refs/namespaces/")?.split_once('/'))
            .filter_map(|(ns, _)| ns.strip_suffix("-out").or(ns.strip_suffix("-in")))
            .map(String::from)
            .collect();
        threads.dedup();
        threads.sort();
        threads.dedup();
        threads
    }
}

/// The thread's own size, as Refs::walk has it, reading the refs for it alone.
#[cfg(test)]
pub fn own_size(repo: &Path, thread: &str) -> Option<u64> {
    Refs::read(repo).ok()?.walk(repo, &Lane::of(thread)).size()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "integration")]
    use crate::tempdir::{self, git as g};
    #[cfg(feature = "integration")]
    use std::process::Command;

    /// Real git: the lane's namespaces in a repo, and the remote that reads and writes them.
    #[cfg(feature = "integration")]
    struct Fixture {
        _env: tempdir::Isolated,
        _tmp: tempdir::Dir,
        repo: PathBuf,
        head: String,
    }

    #[cfg(feature = "integration")]
    impl Fixture {
        fn new() -> Fixture {
            let env = tempdir::isolated();
            // What the lane's hook runs.
            tempdir::set(&env, "BOTTLE_CLI", tempdir::bottle().to_str().unwrap());
            let tmp = tempdir::Dir::new();
            let repo = tempdir::repo(&tmp.path().join("project"));
            Lane::of("t").register(&repo).unwrap();
            let head = g(&["-C", repo.to_str().unwrap(), "rev-parse", "HEAD"]);
            Fixture {
                _env: env,
                _tmp: tmp,
                repo,
                head,
            }
        }

        fn git(&self, args: &[&str]) -> String {
            let mut all = vec!["-C", self.repo.to_str().unwrap()];
            all.extend(args);
            g(&all)
        }

        /// What the agent's `git push agent` lands as: a ref in the out lane.
        fn bottle_pushes(&self, branch: &str, commit: &str) {
            self.git(&[
                "update-ref",
                &format!("refs/namespaces/t-out/refs/heads/{branch}"),
                commit,
            ]);
        }

        /// A commit in the repo's object store that no branch reaches, as a bottle's push leaves.
        fn new_commit(&self, message: &str) -> String {
            let tree = self.git(&["rev-parse", "HEAD^{tree}"]);
            self.git(&["commit-tree", &tree, "-p", &self.head, "-m", message])
        }

        fn push(&self, args: &[&str]) -> std::process::Output {
            Command::new("git")
                .arg("push")
                .args(args)
                .current_dir(&self.repo)
                .output()
                .unwrap()
        }

        fn lane(&self) -> BTreeMap<String, String> {
            Lane::of("t").branches(&self.repo, OUT, false).unwrap()
        }
    }

    #[cfg(feature = "integration")]
    fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn the_bottle_is_served_each_lane_as_a_remote_of_its_own() {
        assert_eq!(
            Lane::of("t").bottle_remotes(),
            ["agent:fetch=ns/t-out,push=ns/t-out", "user:fetch=ns/t-in"]
        );
    }

    #[test]
    fn a_threads_lane_in_a_store_every_repo_shares_is_named_for_its_repo_too() {
        let own = Lane::of("fix-it");
        assert_eq!(
            (own.out(), own.in_()),
            ("fix-it-out".into(), "fix-it-in".into())
        );
        assert_eq!(own.remote(), "bottle/fix-it");
        let shared = Lane::of_repos("app-1234", "fix-it");
        assert_eq!(shared.out(), "app-1234-fix-it-out");
        assert_eq!(shared.remote(), "bottle/app-1234/fix-it");
    }

    #[cfg(feature = "integration")]
    #[test]
    fn fetching_the_remote_reads_the_out_lane() {
        let lane = Fixture::new();
        let commit = lane.new_commit("agent work");
        lane.bottle_pushes("genie/t-1", &commit);
        lane.git(&["fetch", "-q", "bottle/t"]);
        assert_eq!(lane.git(&["rev-parse", "bottle/t/genie/t-1"]), commit);
        lane.git(&["switch", "-q", "genie/t-1"]); // tracks it, with no more setup
        assert_eq!(
            lane.git(&["rev-parse", "--abbrev-ref", "@{u}"]),
            "bottle/t/genie/t-1"
        );
    }

    #[cfg(feature = "integration")]
    #[test]
    fn pushing_to_the_remote_writes_the_in_lane() {
        let lane = Fixture::new();
        lane.git(&["push", "-q", "bottle/t", "main:refs/heads/handed"]);
        assert_eq!(
            Lane::of("t").branches(&lane.repo, IN, false).unwrap(),
            map(&[("handed", &lane.head)])
        );
        assert_eq!(lane.lane(), map(&[]));
    }

    #[cfg(feature = "integration")]
    #[test]
    fn registering_twice_leaves_one_of_each() {
        let lane = Fixture::new();
        Lane::of("t").register(&lane.repo).unwrap();
        for key in ["url", "fetch", "uploadpack", "receivepack"] {
            let values = lane.git(&["config", "--get-all", &format!("remote.bottle/t.{key}")]);
            assert_eq!(values.lines().count(), 1, "{key}");
        }
    }

    #[cfg(feature = "integration")]
    #[test]
    fn unintegrated_is_by_reachability() {
        let lane = Fixture::new();
        lane.bottle_pushes("genie/t-1", &lane.new_commit("agent work"));
        lane.bottle_pushes("merged", &lane.head);
        assert_eq!(
            Lane::of("t").unintegrated(&lane.repo).unwrap(),
            ["genie/t-1"]
        );
        lane.git(&["fetch", "-q", "bottle/t"]);
        assert_eq!(
            Lane::of("t").unintegrated(&lane.repo).unwrap(),
            ["genie/t-1"]
        ); // the remote's copy goes with the lane
        lane.git(&["branch", "kept", "bottle/t/genie/t-1"]);
        assert!(Lane::of("t").unintegrated(&lane.repo).unwrap().is_empty());
    }

    #[cfg(feature = "integration")]
    #[test]
    fn unsaved_is_whats_neither_in_the_lane_nor_the_repo() {
        let lane = Fixture::new();
        let pushed = lane.new_commit("pushed");
        lane.bottle_pushes("genie/t-1", &pushed);
        let missing = "1".repeat(40);
        let tips = map(&[
            ("genie/t-1", &pushed),
            ("main", &lane.head),
            ("local", &missing),
        ]);
        assert_eq!(Lane::of("t").unsaved(&lane.repo, &tips).unwrap(), ["local"]);
    }

    #[cfg(feature = "integration")]
    #[test]
    fn forget_removes_both_lanes_and_the_remote() {
        let lane = Fixture::new();
        lane.bottle_pushes("genie/t-1", &lane.new_commit("agent work"));
        lane.git(&["push", "-q", "bottle/t", "main:refs/heads/handed"]);
        lane.git(&["fetch", "-q", "bottle/t"]);
        Lane::of("t")
            .forget(&crate::task::tests::unwatched(), &lane.repo)
            .unwrap();
        let refs = lane.git(&["for-each-ref", "--format=%(refname)"]);
        assert!(
            !refs.contains("namespaces") && !refs.contains("bottle/t"),
            "{refs}"
        );
        assert_eq!(lane.git(&["remote"]), "");
        Lane::of("t")
            .forget(&crate::task::tests::unwatched(), &lane.repo)
            .unwrap(); // and again, with nothing left: fine
    }

    #[cfg(feature = "integration")]
    #[test]
    fn a_branch_of_yours_tracking_another_remote_keeps_what_a_lane_of_its_name_has() {
        let tmp = tempdir::Dir::new();
        let path = tempdir::repo(&tmp.path().join("r"));
        let p = path.to_str().unwrap();
        let git = |args: &[&str]| g(&[&["-C", p], args].concat());
        git(&["switch", "-q", "-c", "release"]);
        git(&["commit", "-q", "--allow-empty", "-m", "release's own"]);
        git(&["switch", "-q", "main"]);
        git(&[
            "update-ref",
            "refs/namespaces/t-out/refs/heads/release",
            "release",
        ]);
        // Tracking origin's: yours, not the thread's, so it keeps it.
        git(&["remote", "add", "origin", "/nowhere"]);
        git(&["config", "branch.release.remote", "origin"]);
        git(&["config", "branch.release.merge", "refs/heads/release"]);
        assert_eq!(own_size(&path, "t"), Some(0));
        // Tracking nothing, of its name: the thread's, and gone with it.
        git(&["config", "--unset", "branch.release.remote"]);
        git(&["config", "--unset", "branch.release.merge"]);
        assert!(own_size(&path, "t").unwrap() > 0);
    }

    #[cfg(feature = "integration")]
    #[test]
    fn another_threads_lane_is_left_alone() {
        let lane = Fixture::new();
        Lane::of("t-2").register(&lane.repo).unwrap();
        lane.git(&[
            "update-ref",
            "refs/namespaces/t-2-out/refs/heads/x",
            &lane.head,
        ]);
        Lane::of("t")
            .forget(&crate::task::tests::unwatched(), &lane.repo)
            .unwrap();
        assert_eq!(
            Lane::of("t-2").branches(&lane.repo, OUT, false).unwrap(),
            map(&[("x", &lane.head)])
        );
        assert_eq!(lane.git(&["remote"]), "bottle/t-2");
    }

    #[cfg(feature = "integration")]
    #[test]
    fn renaming_moves_both_lanes_and_the_remote() {
        let lane = Fixture::new();
        let work = lane.new_commit("agent work");
        lane.bottle_pushes("genie/t-1", &work);
        lane.git(&["push", "-q", "bottle/t", "main:refs/heads/handed"]);
        Lane::of("t").rename(&lane.repo, &Lane::of("u")).unwrap();
        assert_eq!(
            Lane::of("u").branches(&lane.repo, OUT, false).unwrap(),
            map(&[("genie/t-1", &work)])
        );
        assert_eq!(
            Lane::of("u").branches(&lane.repo, IN, false).unwrap(),
            map(&[("handed", &lane.head)])
        );
        assert_eq!(lane.lane(), map(&[]));
        assert_eq!(lane.git(&["remote"]), "bottle/u");
        let pack = lane.git(&["config", "remote.bottle/u.uploadpack"]);
        assert_eq!(pack, "git --namespace=u-out upload-pack");
    }

    /// A delete pushed to the lane remote: the agent's branch goes too, if it's still what was
    /// fetched.
    #[cfg(feature = "integration")]
    fn fetched() -> (Fixture, String) {
        let lane = Fixture::new();
        let work = lane.new_commit("agent work");
        lane.bottle_pushes("genie/t-1", &work);
        lane.git(&["fetch", "-q", "bottle/t"]);
        (lane, work)
    }

    #[cfg(feature = "integration")]
    #[test]
    fn a_deleted_branch_goes_from_the_agents_lane_with_its_tracking_ref_and_versions() {
        let (lane, _) = fetched();
        let version = "refs/namespaces/t-out/refs/versions/genie/t-1/1";
        lane.git(&["update-ref", version, "HEAD"]);
        let result = lane.push(&["bottle/t", ":refs/heads/genie/t-1"]);
        let said = String::from_utf8_lossy(&result.stderr);
        assert!(result.status.success(), "{said}");
        assert!(
            said.contains("bottle: deleted genie/t-1 from the agent's lane"),
            "{said}"
        );
        assert_eq!(lane.lane(), map(&[]));
        assert_eq!(
            lane.git(&[
                "for-each-ref",
                "--format=%(refname)",
                "refs/remotes/bottle/t/"
            ]),
            ""
        );
        assert_eq!(
            lane.git(&["for-each-ref", "--format=%(refname)", version]),
            ""
        );
    }

    #[cfg(feature = "integration")]
    #[test]
    fn one_the_agent_pushed_to_since_is_kept_and_the_push_refused() {
        let (lane, _) = fetched();
        let later = lane.new_commit("more");
        lane.bottle_pushes("genie/t-1", &later);
        let result = lane.push(&["bottle/t", ":refs/heads/genie/t-1"]);
        let said = String::from_utf8_lossy(&result.stderr);
        assert!(!result.status.success());
        assert!(
            said.contains(
                "bottle: kept genie/t-1: the agent has pushed to it since you fetched it"
            ),
            "{said}"
        );
        assert_eq!(lane.lane(), map(&[("genie/t-1", &later)]));
    }

    #[cfg(feature = "integration")]
    #[test]
    fn one_alongside_a_handover_goes_too() {
        let (lane, _) = fetched();
        let result = lane.push(&["bottle/t", "main", ":refs/heads/genie/t-1"]);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(lane.lane(), map(&[]));
        assert!(
            Lane::of("t")
                .branches(&lane.repo, IN, false)
                .unwrap()
                .contains_key("main")
        );
    }

    #[cfg(feature = "integration")]
    #[test]
    fn curate_integrating_it_deletes_it() {
        let (lane, _) = fetched();
        let curate = concat!(env!("CARGO_MANIFEST_DIR"), "/../../bin/curate");
        let run = |args: &[&str]| {
            Command::new(curate)
                .args(args)
                .current_dir(&lane.repo)
                .output()
                .unwrap()
        };
        lane.git(&["switch", "-q", "genie/t-1"]);
        for args in [&["start", "--from", lane.head.as_str()][..], &["read"]] {
            let result = run(args);
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
        }
        lane.git(&["add", "-A"]);
        let result = run(&["integrate", "--into", "main"]);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(
            String::from_utf8_lossy(&result.stdout).contains("Deleted genie/t-1 from bottle/t.")
        );
        assert_eq!(lane.lane(), map(&[]));
    }
}
