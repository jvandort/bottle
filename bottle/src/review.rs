//! Reviewing what threads propose to the notes they share (notes.rs): what's waiting, in which
//! store, and accepting it or deleting it.
//!
//! A proposal is a branch in a thread's lane of a store -- `refs/namespaces/<ns>/refs/heads/<b>`,
//! read straight from the store, as no fetch is needed to see it -- with something your main
//! doesn't have. Content, not commits: a lane's branch whose changes are all on main already (a
//! thread's main, the same as yours) waits for nothing.
//!
//! The review itself is curate's (curate/), run as a program: `curate review`, then staging, then
//! `curate integrate`, which deletes the branch from the lane (lanes.rs). Accepting a proposal
//! you've read is those three, the staging being everything: its diff was the review. Its commits
//! stay the agent's (`--no-adopt`).

use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};

use crate::git::git;
use crate::repos::{self, Repo};
use crate::{lanes, notes};

/// Whose commits a proposal's are: every bottle's agent.
const AGENT: &str = "genie";

/// A store of shared notes, as the TUI shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct Store {
    /// Short, for a proposal's row: `global`, or the repo's name.
    pub label: String,
    /// For opening it: `global notes`, `bottle's notes`.
    pub title: String,
    pub path: PathBuf,
}

/// A repo's store of the notes its threads share.
pub fn repo_store(repo: &Repo) -> Store {
    Store {
        label: repo.name.clone(),
        title: format!("{}'s notes", repo.name),
        path: repo.directory().join(notes::REPO_STORE),
    }
}

/// The store of the notes every repo's threads share.
pub fn global_store() -> Store {
    Store {
        label: "global".into(),
        title: "global notes".into(),
        path: notes::global_path(),
    }
}

impl Store {
    /// Whether it's been made: a thread of its repo's (or any, for the global) has started.
    pub fn exists(&self) -> bool {
        self.path.join(".git").exists()
    }

    /// What's waiting in it; nothing if it hasn't been made.
    pub fn waiting(&self) -> Result<Vec<Proposal>, String> {
        if self.exists() {
            pending(self)
        } else {
            Ok(Vec::new())
        }
    }
}

/// A branch a thread proposes, and what it changes.
#[derive(Debug, Clone, PartialEq)]
pub struct Proposal {
    pub store: Store,
    /// Your remote for the thread's lane: `bottle/<thread>`, `bottle/<repo key>/<thread>`.
    pub remote: String,
    /// Who: the thread, and in the global store its repo, as `<repo>/<thread>`.
    pub thread: String,
    pub branch: String,
    /// Where it is in the store, unfetched.
    pub lane_ref: String,
    /// The files it changes.
    pub files: Vec<String>,
}

impl Proposal {
    /// Whether it changes what agents are given without asking (notes.rs): rules/.
    pub fn rules(&self) -> bool {
        self.files.iter().any(|f| f.starts_with("rules/"))
    }
}

/// What's waiting in `store`, by thread then branch.
pub fn pending(store: &Store) -> Result<Vec<Proposal>, String> {
    let path = &store.path;
    // Each lane remote's namespace, from how it reads it (lanes.rs).
    let config = git(
        &["config", "--get-regexp", r"^remote\..*\.uploadpack$"],
        Some(path),
    )
    .unwrap_or_default();
    let mut lanes = Vec::new();
    for line in config.lines() {
        let Some((key, value)) = line.split_once(' ') else {
            continue;
        };
        let remote = &key["remote.".len()..key.len() - ".uploadpack".len()];
        if let Some(ns) = value
            .strip_prefix("git --namespace=")
            .and_then(|rest| rest.strip_suffix(" upload-pack"))
        {
            lanes.push((ns.to_string(), remote.to_string()));
        }
    }
    // Every lane's branches at once: a git process each would be one per thread.
    let every = if lanes.is_empty() {
        String::new()
    } else {
        git(
            &["for-each-ref", "--format=%(refname)", "refs/namespaces/"],
            Some(path),
        )?
    };
    let mut found = Vec::new();
    for (ns, remote) in lanes {
        let prefix = format!("refs/namespaces/{ns}/refs/heads/");
        for lane_ref in every.lines().filter(|r| r.starts_with(&prefix)) {
            let files = git(
                &["diff", "--name-only", &format!("main...{lane_ref}")],
                Some(path),
            )?;
            if files.is_empty() {
                continue;
            }
            found.push(Proposal {
                store: store.clone(),
                thread: thread_of(&remote),
                remote: remote.clone(),
                branch: lane_ref[prefix.len()..].to_string(),
                lane_ref: lane_ref.to_string(),
                files: files.lines().map(String::from).collect(),
            });
        }
    }
    found.sort_by(|a, b| (&a.thread, &a.branch).cmp(&(&b.thread, &b.branch)));
    Ok(found)
}

/// Who a lane remote is, `bottle/` or not: `bottle/fix-it` is fix-it; `bottle/<repo key>/fix-it`, a
/// thread of another repo's, or the global store's, is `<repo>/fix-it`, by the repo's name where
/// bottle knows it.
pub(crate) fn thread_of(remote: &str) -> String {
    let rest = remote.strip_prefix("bottle/").unwrap_or(remote);
    match rest.split_once('/') {
        Some((key, thread)) => {
            let repo = repos::known()
                .into_iter()
                .find(|r| r.key() == key)
                .map_or(key.to_string(), |r| r.name);
            format!("{repo}/{thread}")
        }
        None => rest.to_string(),
    }
}

/// The program that reviews: curate, from PATH, or BOTTLE_CURATE.
pub(crate) fn curate() -> String {
    std::env::var("BOTTLE_CURATE").unwrap_or_else(|_| "curate".into())
}

/// Whether there's a curate. bottle does without: a branch is checked out rather than reviewed, and a
/// proposal is merged, each as git does it.
pub fn has_curate() -> bool {
    crate::obsidian::on_path(&curate())
}

/// Check out the branch `tracking` (`<remote>/<branch>`), fetched, in `dir`, on the terminal: your
/// branch of it if you've one, else a new one. git says why if it can't, as with changes in the way.
fn check_out(on: OnTerminal, dir: &Path, tracking: &str, branch: &str) -> Result<(), String> {
    let upstream = format!("{branch}@{{upstream}}");
    let tracked = git(&["rev-parse", "--abbrev-ref", &upstream], Some(dir));
    if tracked.is_ok_and(|t| t == tracking) {
        return run(on, dir, "git", &["switch", branch]);
    }
    run(
        on,
        dir,
        "git",
        &["switch", "--track", "-c", branch, tracking],
    )
}

/// What runs a program on the terminal of whoever asked, and waits for it: a review is read and
/// answered there. The CLI's to give, as this has no terminal of its own.
pub type OnTerminal<'a> = &'a dyn Fn(&mut Command) -> std::io::Result<ExitStatus>;

/// Runs `program` in `dir`, by `on`; Err says what failed.
fn run(on: OnTerminal, dir: &Path, program: &str, args: &[&str]) -> Result<(), String> {
    let status = on(Command::new(program).args(args).current_dir(dir)).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound && program == curate() {
            "curate isn't on your PATH: it's bin/curate in bottle's repo".to_string()
        } else {
            format!("{program}: {e}")
        }
    })?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("`{program} {}` failed", args.join(" ")))
    }
}

/// The commit the proposal is at, in the store, now.
pub fn tip(p: &Proposal) -> Result<String, String> {
    git(&["rev-parse", &p.lane_ref], Some(&p.store.path))
}

/// Show the proposal's changes, as git shows a diff: paged, in color, with your diff settings.
/// The commit they're the changes of, for accepting that and nothing since.
pub fn diff(on: OnTerminal, p: &Proposal) -> Result<String, String> {
    let shown = tip(p)?;
    run(
        on,
        &p.store.path,
        "git",
        &["diff", &format!("main...{shown}")],
    )?;
    Ok(shown)
}

/// The proposal fetched: the remote branch curate reviews.
fn fetched(p: &Proposal) -> Result<String, String> {
    git(&["fetch", "-q", &p.remote], Some(&p.store.path))?;
    Ok(format!("{}/{}", p.remote, p.branch))
}

/// Where curate's review of `branch` in `dir` starts, if it has one: `curate status --porcelain
/// <branch>`, which says nothing for a branch with none.
fn review_base(dir: &Path, branch: &str) -> Result<Option<String>, String> {
    let out = Command::new(curate())
        .args(["status", "--porcelain", branch])
        .current_dir(dir)
        .output()
        .map_err(|e| format!("{}: {e}", curate()))?;
    if !out.status.success() {
        return Err(format!(
            "`{} status --porcelain {branch}` failed: {}",
            curate(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .find_map(|line| line.strip_prefix("base="))
        .map(String::from))
}

/// Start (or go back to) curate's review of the proposal, for you to carry on with. Where it
/// starts is curate's to ask, where it left main the best guess. Without curate, it's checked out.
pub fn begin_review(on: OnTerminal, p: &Proposal) -> Result<(), String> {
    let tracking = fetched(p)?;
    if !has_curate() {
        return check_out(on, &p.store.path, &tracking, &p.branch);
    }
    run(on, &p.store.path, &curate(), &["review", &tracking])
}

/// Start (or go back to) curate's review of the branch `branch` of the lane at `place`, in its repo:
/// the lane fetched first, by its remote. Where its clean line starts is curate's to ask, on the
/// terminal, from the branch's history, where it left main the best guess: a branch stacked on
/// another starts where that one ends, and only you know which. A review already begun is gone back
/// to. Without curate, it's checked out.
pub fn begin_branch_review(
    on: OnTerminal,
    place: &lanes::Place,
    branch: &str,
) -> Result<(), String> {
    let remote = place.lane.remote();
    git(&["fetch", "-q", remote], Some(&place.repo))?;
    let tracking = format!("{remote}/{branch}");
    if !has_curate() {
        return check_out(on, &place.repo, &tracking, branch);
    }
    run(on, &place.repo, &curate(), &["review", &tracking])
}

/// Accept the proposal whole, onto main: what was read was all of it. Its commits stay the
/// agent's, and curate deletes the branch from the lane. Replayed onto main if main has moved on
/// since its review's base. `shown` is the commit you read: if the thread has pushed since,
/// nothing is accepted, as what you'd accept isn't what you read. A review of it begun already
/// (with `c`) is gone back to and finished; else one is begun where it left main, nothing asked.
/// Without curate, git merges it.
pub fn accept(on: OnTerminal, p: &Proposal, shown: &str) -> Result<String, String> {
    let path = &p.store.path;
    let tracking = fetched(p)?;
    if git(&["rev-parse", &tracking], Some(path))? != shown {
        return Err(format!(
            "{} from {} has changed since you read it, so nothing was accepted. Read it again",
            p.branch, p.thread
        ));
    }
    if !has_curate() {
        return merge(on, p, &tracking, shown);
    }
    let base = match review_base(path, &tracking)? {
        Some(base) => {
            run(on, path, &curate(), &["review", &tracking])?;
            base
        }
        None => {
            let base = git(&["merge-base", "main", &tracking], Some(path))?;
            run(on, path, &curate(), &["review", &tracking, "--from", &base])?;
            base
        }
    };
    git(&["add", "-A"], Some(path))?;
    let mut args = vec!["integrate", "--into", "main", "--no-adopt", AGENT];
    if git(&["rev-parse", "main"], Some(path))? != base {
        args.push("--replay");
    }
    run(on, path, &curate(), &args).map_err(|e| {
        format!(
            "{e}: the review is still open in {}, to finish with curate",
            path.display()
        )
    })?;
    Ok(format!(
        "Accepted {} from {} into {}",
        p.branch, p.thread, p.store.title
    ))
}

/// Accept the proposal as git merges it into main, on the terminal, then delete it from its lane. A
/// merge git can't finish is left as git leaves it, in the store.
fn merge(on: OnTerminal, p: &Proposal, tracking: &str, shown: &str) -> Result<String, String> {
    let path = &p.store.path;
    run(on, path, "git", &["switch", "main"])?;
    run(on, path, "git", &["merge", "--no-edit", tracking]).map_err(|e| {
        format!(
            "{e}: finish it in {}, or undo it with `git merge --abort`",
            path.display()
        )
    })?;
    delete(p, shown)?;
    Ok(format!(
        "Accepted {} from {} into {}",
        p.branch, p.thread, p.store.title
    ))
}

/// Delete the proposal from its thread's lane, unaccepted: its branch there, the versions of it
/// kept there (lanes.rs), and your fetched copy of it. `seen` is the commit you were asked about:
/// if the thread has pushed since, nothing is deleted. Refused while curate has a review of it in
/// the store, which is yours to finish or drop.
pub fn delete(p: &Proposal, seen: &str) -> Result<String, String> {
    let path = Some(p.store.path.as_path());
    let tracking = format!("{}/{}", p.remote, p.branch);
    let fetched = format!("refs/remotes/{tracking}");
    let was_fetched = git(&["rev-parse", "-q", "--verify", &fetched], path).is_ok();
    if was_fetched && has_curate() && review_base(&p.store.path, &tracking)?.is_some() {
        return Err(format!(
            "You've begun reviewing {} from {}, so nothing was deleted. Drop its review with `curate drop` in {} first",
            p.branch,
            p.thread,
            p.store.path.display()
        ));
    }
    if git(&["update-ref", "-d", &p.lane_ref, seen], path).is_err() {
        return Err(format!(
            "{} from {} has changed since you were asked, so nothing was deleted",
            p.branch, p.thread
        ));
    }
    let namespace = p
        .lane_ref
        .strip_prefix("refs/namespaces/")
        .and_then(|rest| rest.split_once("/refs/heads/"))
        .map(|(namespace, _)| namespace);
    if let Some(namespace) = namespace {
        let versions = git(
            &[
                "for-each-ref",
                "--format=%(refname)",
                &lanes::versions_prefix(namespace, &p.branch),
            ],
            path,
        )?;
        for version in versions.lines() {
            git(&["update-ref", "-d", version], path)?;
        }
    }
    if was_fetched {
        git(&["update-ref", "-d", &fetched], path)?;
    }
    Ok(format!(
        "Deleted {} from {}'s lane, so nothing of it reaches {}",
        p.branch, p.thread, p.store.title
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "integration")]
    use crate::tempdir::{self, git as g};

    /// A program run here: these tests' terminal.
    #[cfg(feature = "integration")]
    fn here(command: &mut Command) -> std::io::Result<ExitStatus> {
        command.status()
    }

    fn proposal(files: &[&str]) -> Proposal {
        Proposal {
            store: Store {
                label: "global".into(),
                title: "global notes".into(),
                path: "/n".into(),
            },
            remote: "bottle/t".into(),
            thread: "t".into(),
            branch: "genie/notes-1".into(),
            lane_ref: "refs/namespaces/t-out/refs/heads/genie/notes-1".into(),
            files: files.iter().map(|f| f.to_string()).collect(),
        }
    }

    #[test]
    fn a_proposal_to_rules_is_one_to_what_agents_are_given() {
        assert!(proposal(&["Groovy.md", "rules/index.md"]).rules());
        assert!(!proposal(&["Groovy.md", "notes/rules.md"]).rules());
    }

    /// A store with a thread's lane, as notes.rs makes them, and what the thread pushed into it.
    #[cfg(feature = "integration")]
    struct Lane {
        _env: tempdir::Isolated,
        _tmp: tempdir::Dir,
        store: Store,
    }

    #[cfg(feature = "integration")]
    impl Lane {
        fn new() -> Lane {
            let env = tempdir::isolated();
            tempdir::set(&env, "BOTTLE_CLI", tempdir::bottle().to_str().unwrap());
            tempdir::set(
                &env,
                "BOTTLE_CURATE",
                concat!(env!("CARGO_MANIFEST_DIR"), "/../bin/curate"),
            );
            let tmp = tempdir::Dir::new();
            let path = tmp.path().join("global-notes");
            tempdir::repo(&path);
            crate::lanes::register_remote(&path, "bottle/t", "t-out", "t-in").unwrap();
            Lane {
                _env: env,
                _tmp: tmp,
                store: Store {
                    label: "global".into(),
                    title: "global notes".into(),
                    path,
                },
            }
        }

        fn git(&self, args: &[&str]) -> String {
            let mut all = vec!["-C", self.store.path.to_str().unwrap()];
            all.extend(args);
            g(&all)
        }

        /// A commit by the agent off `parent`, adding `file`, pushed to the lane as `branch`.
        fn proposes(&self, parent: &str, file: &str, branch: &str) -> String {
            self.writes(parent, file, &format!("{file}\n"), branch)
        }

        /// A commit by the agent off `parent`, `file` as `content`, pushed to the lane as `branch`.
        fn writes(&self, parent: &str, file: &str, content: &str, branch: &str) -> String {
            let path = self.store.path.to_str().unwrap();
            let index = self.store.path.join(".git/proposal-index");
            let with_index = |args: &[&str]| {
                let out = std::process::Command::new("git")
                    .args(["-C", path])
                    .args(args)
                    .env("GIT_INDEX_FILE", &index)
                    .env("GIT_AUTHOR_NAME", AGENT)
                    .env("GIT_AUTHOR_EMAIL", "genie@bottle.host")
                    .output()
                    .unwrap();
                assert!(out.status.success(), "{args:?}");
                String::from_utf8(out.stdout).unwrap().trim().to_string()
            };
            std::fs::write(self.store.path.join(".git/proposal"), content).unwrap();
            let blob = with_index(&["hash-object", "-w", ".git/proposal"]);
            with_index(&["read-tree", parent]);
            with_index(&[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("100644,{blob},{file}"),
            ]);
            let tree = with_index(&["write-tree"]);
            let commit = with_index(&[
                "commit-tree",
                &tree,
                "-p",
                parent,
                "-m",
                &format!("add {file}"),
            ]);
            self.git(&[
                "update-ref",
                &format!("refs/namespaces/t-out/refs/heads/{branch}"),
                &commit,
            ]);
            commit
        }
    }

    #[cfg(feature = "integration")]
    #[test]
    fn what_waits_is_what_main_hasnt_got() {
        let lane = Lane::new();
        let main = lane.git(&["rev-parse", "main"]);
        lane.proposes(&main, "rules/index.md", "genie/notes-1");
        // The thread's own main, no different from yours: nothing to review.
        lane.git(&["update-ref", "refs/namespaces/t-out/refs/heads/main", &main]);
        let found = pending(&lane.store).unwrap();
        assert_eq!(found.len(), 1);
        let p = &found[0];
        assert_eq!(
            (p.remote.as_str(), p.thread.as_str(), p.branch.as_str()),
            ("bottle/t", "t", "genie/notes-1")
        );
        assert_eq!(p.files, ["rules/index.md"]);
        assert!(p.rules());
    }

    #[cfg(feature = "integration")]
    #[test]
    fn accepting_one_puts_it_on_main_as_the_agents_and_takes_it_from_the_lane() {
        let lane = Lane::new();
        let main = lane.git(&["rev-parse", "main"]);
        lane.proposes(&main, "Groovy.md", "genie/notes-1");
        lane.proposes(&main, "Voice.md", "genie/notes-2");
        let found = pending(&lane.store).unwrap();
        for p in &found {
            // The second has main moved on since it left it: replayed.
            assert!(
                accept(&here, p, &tip(p).unwrap())
                    .unwrap()
                    .starts_with("Accepted genie/notes-")
            );
        }
        assert_eq!(
            lane.git(&["log", "-2", "--format=%an %s", "main"]),
            "genie add Voice.md\ngenie add Groovy.md"
        );
        assert!(pending(&lane.store).unwrap().is_empty());
        assert_eq!(lane.git(&["for-each-ref", "refs/namespaces/t-out/"]), "");
        assert_eq!(lane.git(&["symbolic-ref", "--short", "HEAD"]), "main");
    }

    #[cfg(feature = "integration")]
    #[test]
    fn one_pushed_to_since_it_was_read_is_not_accepted() {
        let lane = Lane::new();
        let main = lane.git(&["rev-parse", "main"]);
        lane.proposes(&main, "Groovy.md", "genie/notes-1");
        let p = &pending(&lane.store).unwrap()[0];
        let read = tip(p).unwrap();
        // The thread pushes more after it was read.
        lane.proposes(&read, "Voice.md", "genie/notes-1");
        let refused = accept(&here, p, &read).unwrap_err();
        assert!(refused.contains("changed since you read it"), "{refused}");
        // Nothing moved: main as it was, the proposal still waiting, no review begun.
        assert_eq!(lane.git(&["rev-parse", "main"]), main);
        assert_eq!(pending(&lane.store).unwrap().len(), 1);
        assert_eq!(lane.git(&["symbolic-ref", "--short", "HEAD"]), "main");
    }

    #[cfg(feature = "integration")]
    #[test]
    fn deleting_one_takes_it_its_versions_and_your_copy_from_the_store() {
        let lane = Lane::new();
        let main = lane.git(&["rev-parse", "main"]);
        let first = lane.proposes(&main, "Groovy.md", "genie/notes-1");
        lane.proposes(&main, "Voice.md", "genie/notes-2");
        // What it was before a rewrite, as pushes.rs keeps it, and a fetch of the lane.
        lane.git(&[
            "update-ref",
            "refs/namespaces/t-out/refs/versions/genie/notes-1/1",
            &first,
        ]);
        let rewritten = lane.proposes(&main, "Groovy.md", "genie/notes-1");
        lane.git(&["fetch", "-q", "bottle/t"]);
        let found = pending(&lane.store).unwrap();
        let p = found.iter().find(|p| p.branch == "genie/notes-1").unwrap();
        let said = delete(p, &rewritten).unwrap();
        assert_eq!(
            said,
            "Deleted genie/notes-1 from t's lane, so nothing of it reaches global notes"
        );
        let left = pending(&lane.store).unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].branch, "genie/notes-2");
        assert_eq!(
            lane.git(&[
                "for-each-ref",
                "--format=%(refname)",
                "refs/namespaces/t-out/refs/versions/",
                "refs/remotes/bottle/t/genie/notes-1"
            ]),
            ""
        );
        assert_eq!(lane.git(&["rev-parse", "main"]), main);
    }

    #[cfg(feature = "integration")]
    #[test]
    fn one_pushed_to_since_you_were_asked_is_not_deleted() {
        let lane = Lane::new();
        let main = lane.git(&["rev-parse", "main"]);
        let asked = lane.proposes(&main, "Groovy.md", "genie/notes-1");
        let p = &pending(&lane.store).unwrap()[0];
        lane.proposes(&asked, "Voice.md", "genie/notes-1");
        let refused = delete(p, &asked).unwrap_err();
        assert!(
            refused.contains("changed since you were asked"),
            "{refused}"
        );
        assert_eq!(pending(&lane.store).unwrap().len(), 1);
    }

    #[cfg(feature = "integration")]
    #[test]
    fn one_you_began_reviewing_is_not_deleted() {
        let lane = Lane::new();
        let main = lane.git(&["rev-parse", "main"]);
        let asked = lane.proposes(&main, "Groovy.md", "genie/notes-1");
        let p = &pending(&lane.store).unwrap()[0];
        // As begin_review, but with its base given, as there's no terminal to ask on.
        let tracking = fetched(p).unwrap();
        run(
            &here,
            &lane.store.path,
            &curate(),
            &["review", &tracking, "--from", &main],
        )
        .unwrap();
        let refused = delete(p, &asked).unwrap_err();
        assert!(refused.contains("begun reviewing"), "{refused}");
        assert_eq!(pending(&lane.store).unwrap().len(), 1);
    }

    #[cfg(feature = "integration")]
    #[test]
    fn two_that_each_add_a_line_to_the_index_both_go_in() {
        // As notes.rs makes a store: an index's lines are merged by union.
        let lane = Lane::new();
        std::fs::write(
            lane.store.path.join(".gitattributes"),
            "rules/index.md merge=union\n",
        )
        .unwrap();
        std::fs::create_dir_all(lane.store.path.join("rules")).unwrap();
        std::fs::write(
            lane.store.path.join("rules/index.md"),
            "- Voice.md: how to write\n",
        )
        .unwrap();
        lane.git(&["add", "-A"]);
        lane.git(&["commit", "-q", "-m", "the index"]);
        let main = lane.git(&["rev-parse", "main"]);
        let index = |line: &str| format!("- Voice.md: how to write\n{line}\n");
        lane.writes(
            &main,
            "rules/index.md",
            &index("- Groovy.md: in groovy"),
            "genie/notes-1",
        );
        lane.writes(
            &main,
            "rules/index.md",
            &index("- Build.md: to build"),
            "genie/notes-2",
        );
        for p in pending(&lane.store).unwrap() {
            accept(&here, &p, &tip(&p).unwrap()).unwrap();
        }
        let merged = std::fs::read_to_string(lane.store.path.join("rules/index.md")).unwrap();
        assert!(
            merged.contains("Groovy.md") && merged.contains("Build.md"),
            "{merged}"
        );
    }

    #[cfg(feature = "integration")]
    #[test]
    fn a_review_under_way_is_paused_not_lost() {
        let lane = Lane::new();
        let main = lane.git(&["rev-parse", "main"]);
        lane.proposes(&main, "Groovy.md", "genie/notes-1");
        lane.proposes(&main, "Voice.md", "genie/notes-2");
        let found = pending(&lane.store).unwrap();
        // Begun in curate, as c begins it, the base given: no terminal here for curate to ask on.
        let tracking = fetched(&found[0]).unwrap();
        let base = lane.git(&["merge-base", "main", &tracking]);
        run(
            &here,
            &lane.store.path,
            &curate(),
            &["review", &tracking, "--from", &base],
        )
        .unwrap();
        accept(&here, &found[1], &tip(&found[1]).unwrap()).unwrap();
        assert!(lane.git(&["show", "main:Voice.md"]).contains("Voice.md"));
        // The first is still there to go back to.
        let listed = Command::new(curate())
            .arg("list")
            .current_dir(&lane.store.path)
            .output()
            .unwrap();
        let listed = String::from_utf8_lossy(&listed.stdout);
        assert!(listed.contains("genie/notes-1"), "{listed}");
        // And accepting it goes back to it and finishes it, main having moved on since its base.
        let first = &found[0];
        assert!(
            accept(&here, first, &tip(first).unwrap())
                .unwrap()
                .starts_with("Accepted")
        );
        assert!(lane.git(&["show", "main:Groovy.md"]).contains("Groovy.md"));
        assert!(pending(&lane.store).unwrap().is_empty());
        assert_eq!(lane.git(&["symbolic-ref", "--short", "HEAD"]), "main");
    }
}
