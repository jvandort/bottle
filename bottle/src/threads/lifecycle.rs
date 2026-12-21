//! A thread's bottle made, and the thread changed, renamed and deleted.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::advice::{advice, durable, sidecar as sidecar_advice};
use crate::bottles::State;
use crate::engine::{self, Engine, Mount, Order};
use crate::git::git;
use crate::repos::{Repo, check_repo_spec, default_spec};
use crate::{broker, lanes, notes, runners, store};

use super::sessions::ensure_running;
use super::sidecar::{delete_sidecar, make_sidecar, running_sidecar};
use super::state::{state_of, states};
use super::{
    Settings, Thread, WORKSPACE, directory, exists, is_name, mounts, notes_dir, runner_of, save,
    sidecar_base, taken,
};

/// The paths of the mounts the thread's bottle has, as bottle has them -- a bottle made before this
/// bottle may have fewer, or have them elsewhere -- else the thread's.
pub(super) fn bottle_mounts(engine: &Engine, thread: &Thread) -> Result<Vec<String>, String> {
    let row = &engine.status(std::slice::from_ref(&thread.bottle))?[&thread.bottle];
    let paths: Vec<String> = row
        .bottle
        .iter()
        .flat_map(|b| &b.mounts)
        .map(|m| m.path.clone())
        .collect();
    Ok(if paths.is_empty() {
        mounts(thread).into_iter().map(String::from).collect()
    } else {
        paths
    })
}

/// Where the thread's sessions start: its bottle's first mount.
pub(super) fn workdir(engine: &Engine, thread: &Thread) -> Result<String, String> {
    Ok(bottle_mounts(engine, thread)?.remove(0))
}

/// A new thread: its bottle (on `runner`, else the repo's) and its lane. Nothing runs in it until
/// something attaches.
pub fn create(
    engine: &Engine,
    repo: &Repo,
    name: &str,
    base: Option<&str>,
    is_broker: bool,
    runner: Option<&str>,
) -> Result<Thread, String> {
    if !is_name(name) {
        return Err(format!(
            "invalid thread name {}: use lowercase letters and digits, in words joined by '-'",
            crate::quoted(name)
        ));
    }
    if name == notes::REPO_STORE {
        return Err(format!(
            "{} is where the repo's notes are kept: name the thread something else",
            notes::REPO_STORE
        ));
    }
    if let Some(taken) = taken(repo, name) {
        return Err(if exists(repo, name) {
            format!("{taken}; attach with `bottle claude {name}`")
        } else {
            taken
        });
    }
    let thread = Thread {
        name: name.into(),
        bottle: if is_broker {
            broker::NAME.into()
        } else {
            format!("{}-{name}", repo.key())
        },
        created: now(),
        base: base.map(String::from),
        broker: is_broker,
        settings: Settings {
            runner: runner.map(String::from),
            ..Settings::default()
        },
        sidecar: None,
        archived: None,
    };
    // Its bottle's name may have been an older thread's, whose last event isn't this one's agent's.
    crate::activity::forget(&thread.bottle).map_err(|e| format!("{}: {e}", thread.bottle))?;
    make_bottle(engine, repo, &thread)?;
    let registered = (|| {
        if !is_broker {
            lanes::register(&repo.path, name)?;
        }
        save(repo, &thread, Vec::new())
    })();
    if let Err(e) = registered {
        crate::interrupt::shielded(|| undo(engine, repo, &thread));
        return Err(e);
    }
    Ok(thread)
}

/// Create the thread's bottle from the repo's spec as it is now, served the thread's lane.
pub(super) fn make_bottle(engine: &Engine, repo: &Repo, thread: &Thread) -> Result<(), String> {
    if thread.broker {
        repo.remember()?;
        let notes_path = notes::ensure(&notes_dir(repo, &thread.name), "The broker's notes")?;
        let mounts_ = [Mount {
            path: notes::MOUNT.into(),
            repo: notes_path,
            checkout: None,
            remotes: notes::remotes(),
            fetched: true,
            tracks: Some(notes::PUSHED_TO.into()),
        }];
        return engine.create(&Order {
            owner: &directory(repo, &thread.name),
            name: &thread.bottle,
            spec: &engine::validate_spec(&broker::spec())?,
            mounts: &mounts_,
            context: &(broker::CONTEXT.to_string() + &durable(&mounts(thread))),
            runner: None,
            sidecar: None,
        });
    }
    // Checked again each time: a feature can have changed since the spec was saved. The repo's is
    // saved as checked: validating drops what bottle doesn't know.
    let repos_spec = engine::validate_spec(&check_repo_spec(
        repo.spec()?.unwrap_or_else(default_spec),
        false,
    )?)?;
    repo.remember()?;
    if repo.spec()?.as_ref() != Some(&repos_spec) {
        repo.save_spec(&repos_spec)?;
    }
    let spec = if thread.settings.changes_spec() {
        engine::validate_spec(&check_repo_spec(thread.settings.over(&repos_spec), false)?)?
    } else {
        repos_spec
    };
    let notes_path = notes::ensure(
        &notes_dir(repo, &thread.name),
        &format!("Notes of thread {}", thread.name),
    )?;
    let mut repos_ = vec![
        Mount {
            path: WORKSPACE.into(),
            repo: repo.path.clone(),
            checkout: thread.base.clone(),
            remotes: lanes::bottle_remotes(&thread.name),
            fetched: false,
            tracks: None,
        },
        // Fetched, as the shared notes are: nearly all its objects are the agent's, in the bottle
        // already, and a snapshot keeps them; mounted, it would cost a VM one of the few devices it
        // can have on x86_64.
        Mount {
            path: notes::MOUNT.into(),
            repo: notes_path,
            checkout: None,
            remotes: notes::remotes(),
            fetched: true,
            tracks: Some(notes::PUSHED_TO.into()),
        },
    ];
    for shared in notes::shared(repo, &thread.name) {
        repos_.push(Mount {
            path: shared.mount.into(),
            repo: shared.ensure()?,
            checkout: None,
            remotes: shared.remotes(),
            // Small, and every thread has two: mounted, they'd cost a VM two of the few devices
            // it can have on x86_64.
            fetched: true,
            // Its main is the user's, as they approved it.
            tracks: Some(notes::APPROVED.into()),
        });
    }
    let mut told = String::new();
    let mut sidecar_bottle = None;
    match &thread.sidecar {
        None => {
            // One left from before it was taken away: it pushes into the thread's lane, as this
            // bottle will.
            if !delete_sidecar(engine, thread)? {
                return Err(format!(
                    "thread {}'s old sidecar is left on a runner that's off, pushing where its bottle would: \
                     turn the runner on, then try again",
                    thread.name
                ));
            }
        }
        Some(sidecar) => match make_sidecar(engine, repo, thread, &repos_) {
            // The thread is what's wanted: it goes on without, as when its sidecar doesn't start.
            Err(e) => crate::log::say!(
                "threads",
                "bottle: thread {name} goes on without its sidecar ({e}); it comes with the thread's next bottle: \
                 pause and resume it (`bottle pause {name}`, then `bottle claude {name}`)",
                name = thread.name
            ),
            Ok(()) => {
                told = sidecar_advice(
                    sidecar.runner.as_deref().unwrap_or_default(),
                    &sidecar.over(&sidecar_base()),
                );
                sidecar_bottle = Some(thread.sidecar_bottle());
            }
        },
    }
    // The thread's name goes with its bottle, so a bottle that lists the others sees which thread
    // each is.
    let mut labelled = spec.clone();
    labelled.labels = BTreeMap::from([("thread".into(), thread.name.clone())]);
    let runner = runner_of(repo, thread)?;
    let made = engine
        .create(&Order {
            owner: &directory(repo, &thread.name),
            name: &thread.bottle,
            spec: &labelled,
            mounts: &repos_,
            context: &advice(&thread.name, &repo.name, &mounts(thread), &told),
            runner: runner.as_deref(),
            sidecar: sidecar_bottle.as_deref(),
        })
        .map_err(|e| elsewhere(thread, runner.as_deref(), e));
    if let Err(e) = made {
        if thread.sidecar.is_some()
            && let Err(cleanup) = crate::interrupt::shielded(|| delete_sidecar(engine, thread))
        {
            // What went wrong is the bottle's: this is said beside it.
            crate::log::say!("threads", "bottle: {cleanup}");
        }
        return Err(e);
    }
    Ok(())
}

/// `e`, from making the thread's bottle on `runner`, with where else it can go, if the runner's
/// detached: one turned off for good may be the reason.
pub(super) fn elsewhere(thread: &Thread, runner: Option<&str>, e: String) -> String {
    let Some(runner) = runner else {
        return e;
    };
    if !crate::runner::detached().is_ok_and(|d| d.get(runner).copied().unwrap_or(false)) {
        return e;
    }
    format!(
        "{e}; or make its bottle on this machine instead: `bottle claude {name} --runner local`",
        name = thread.name
    )
}

/// The bottle a command for the thread runs in: its own, the thread brought to running first
/// (resumed, if it's paused), as attach does; or, with `sidecar`, its sidecar, while the thread
/// runs.
pub(super) fn bottle_for(
    engine: &Engine,
    repo: &Repo,
    thread: &Thread,
    sidecar: bool,
) -> Result<String, String> {
    if sidecar {
        return running_sidecar(engine, repo, thread);
    }
    if !thread.broker {
        lanes::register(&repo.path, &thread.name)?;
    }
    ensure_running(engine, repo, thread)?;
    Ok(thread.bottle.clone())
}

/// The thread, with `settings` from its next bottle on; its spec, over the repo's, checked first.
///
/// A paused thread resumes on the runner they come to. One with a bottle elsewhere is refused: its
/// work is in that bottle, and pausing it is what brings it back here, to go on.
pub fn set_settings(
    engine: &Engine,
    repo: &Repo,
    thread: &Thread,
    settings: Settings,
) -> Result<Thread, String> {
    if thread.broker {
        return Err(
            "the broker's bottle is bottle's: it runs on this machine, from bottle's spec".into(),
        );
    }
    if settings.changes_spec() {
        check_repo_spec(engine::validate_spec(&settings.spec(repo)?)?, false)?;
    }
    let runner = settings.runner(repo)?;
    let runner = runner.as_deref().unwrap_or(runners::LOCAL);
    let row = states(engine, repo, std::slice::from_ref(thread))?
        .remove(&thread.name)
        .unwrap();
    let place = row
        .status
        .bottle
        .as_ref()
        .map_or(runners::LOCAL, |b| b.runner.as_str());
    let state = row.status.state;
    if !matches!(state, State::Paused | State::Missing) && place != runner {
        return Err(format!(
            "thread {name}'s bottle is on {place}; pause it first (`bottle pause {name}`), and it resumes on {runner}",
            name = thread.name
        ));
    }
    if thread.settings == settings {
        return Ok(thread.clone());
    }
    let changed = Thread {
        settings,
        ..thread.clone()
    };
    save(repo, &changed, Vec::new())?;
    Ok(changed)
}

/// What create did, undone, as far as it got.
pub(super) fn undo(engine: &Engine, repo: &Repo, thread: &Thread) {
    let _ = engine.delete(&thread.bottle);
    if !thread.broker {
        let _ = lanes::forget(&repo.path, &thread.name);
    }
    let _ = fs::remove_dir_all(directory(repo, &thread.name));
}

/// Call the thread `new`: its record, its lane and its remote, and the bottle it gets next.
///
/// Only without a bottle: a bottle's name is its thread's, and can't change, so a running or
/// stopped thread is paused first. Its branches keep their names; the addresses other bottles had
/// for it stop working, as its bottle's name changes.
pub fn rename(engine: &Engine, repo: &Repo, thread: &Thread, new: &str) -> Result<Thread, String> {
    if !is_name(new) {
        return Err(format!(
            "invalid thread name {}: use lowercase letters and digits, in words joined by '-'",
            crate::quoted(new)
        ));
    }
    if new == notes::REPO_STORE {
        return Err(format!(
            "{} is where the repo's notes are kept: name the thread something else",
            notes::REPO_STORE
        ));
    }
    if let Some(taken) = taken(repo, new) {
        return Err(taken);
    }
    if thread.broker {
        return Err("the broker is called the broker".into());
    }
    let state = state_of(engine, repo, thread)?;
    if !matches!(state, State::Paused | State::Missing) {
        return Err(format!(
            "thread {name} has a bottle, whose name can't change: pause it first (`bottle pause {name}`), then rename it",
            name = thread.name
        ));
    }
    lanes::rename(&repo.path, &thread.name, new)?;
    notes::rename_shared(repo, &thread.name, new)?;
    fs::rename(directory(repo, &thread.name), directory(repo, new)).map_err(|e| e.to_string())?;
    let renamed = Thread {
        name: new.into(),
        bottle: format!("{}-{new}", repo.key()),
        ..thread.clone()
    };
    save(repo, &renamed, Vec::new())?;
    crate::activity::rename(&thread.bottle, &renamed.bottle)
        .map_err(|e| format!("{}: {e}", renamed.bottle))?;
    crate::log::log!("threads", "{}: renamed {new}", thread.name);
    Ok(renamed)
}

/// Delete the thread: its bottle, its lane and remote, and its record and snapshot. Not its notes,
/// unless there's nothing in them: they stay where they are, for the menu to show among what
/// deleted threads left, and a new thread of the same name finds them.
pub fn delete(engine: &Engine, repo: &Repo, thread: &Thread) -> Result<(), String> {
    if !matches!(
        state_of(engine, repo, thread)?,
        State::Missing | State::Paused
    ) {
        engine.delete(&thread.bottle)?;
    }
    if !thread.broker {
        delete_sidecar(engine, thread)?;
        lanes::forget(&repo.path, &thread.name)?;
    }
    let dir = directory(repo, &thread.name);
    let kept = notes_dir(repo, &thread.name);
    for entry in fs::read_dir(&dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .flatten()
    {
        let path = entry.path();
        if path == kept {
            continue;
        }
        let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
        let removed = if is_dir {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
        removed.map_err(|e| format!("{}: {e}", path.display()))?;
    }
    if kept.exists() && notes::is_empty(&kept) {
        fs::remove_dir_all(&kept).map_err(|e| format!("{}: {e}", kept.display()))?;
    }
    if !kept.exists() {
        fs::remove_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    crate::activity::forget(&thread.bottle).map_err(|e| format!("{}: {e}", thread.bottle))?;
    crate::log::log!("threads", "{}: deleted", thread.name);
    Ok(())
}

/// The branch the repo's work lands on: origin's default, else `main`, else what's checked out.
fn main_of(repo: &Repo) -> String {
    git(
        &["symbolic-ref", "-q", "refs/remotes/origin/HEAD"],
        Some(&repo.path),
    )
    .ok()
    .filter(|r| !r.is_empty())
    .unwrap_or_else(|| {
        if crate::git::succeeds(
            &["rev-parse", "-q", "--verify", "refs/heads/main"],
            Some(&repo.path),
        ) {
            "refs/heads/main".into()
        } else {
            "HEAD".into()
        }
    })
}

/// What merging `thread`'s branch `branch`, in its lane, into the repo's main would change, in a
/// few words; None if nothing would: all of it is there already, however it got there (squashed,
/// say). Its content, not its commits.
pub fn unmerged(repo: &Repo, thread: &str, branch: &str) -> Result<Option<String>, String> {
    let mut lane = format!(
        "refs/namespaces/{}/refs/heads/{branch}",
        lanes::namespace(thread, lanes::OUT)
    );
    // One the agent deleted: what it was last.
    if !crate::git::succeeds(&["rev-parse", "-q", "--verify", &lane], Some(&repo.path))
        && let Some((n, _)) = lanes::versions(&repo.path, thread)?
            .remove(branch)
            .and_then(|v| v.last().cloned())
    {
        lane = format!(
            "{}{n}",
            lanes::versions_prefix(&lanes::namespace(thread, lanes::OUT), branch)
        );
    }
    let main = main_of(repo);
    let merged = std::process::Command::new("git")
        .args(["merge-tree", "--write-tree", &main, &lane])
        .current_dir(&repo.path)
        .output()
        .map_err(|e| format!("git: {e}"))?;
    let tree = String::from_utf8_lossy(&merged.stdout)
        .lines()
        .next()
        .unwrap_or_default()
        .to_string();
    let (main_short, already) = (short(&main), in_main_already(repo, &main, &lane)?);
    if !merged.status.success() {
        return Ok(Some(format!("it conflicts with {main_short}{already}")));
    }
    if tree
        == git(
            &["rev-parse", &format!("{main}^{{tree}}")],
            Some(&repo.path),
        )?
    {
        return Ok(None);
    }
    let stat = git(&["diff", "--shortstat", &main, &tree], Some(&repo.path))?;
    Ok(Some(format!(
        "into {main_short}, it would change {}{already}",
        stat.trim()
    )))
}

/// How many of `branch`'s commits `main` has already, as the same change (git cherry's, so a
/// rebased copy counts, as one integrated from a later branch of its feature is): ", though 16 of
/// its 17 commits are in main already", or nothing if none are.
fn in_main_already(repo: &Repo, main: &str, branch: &str) -> Result<String, String> {
    let cherry = git(&["cherry", main, branch], Some(&repo.path))?;
    let all = cherry.lines().count();
    let there = cherry.lines().filter(|l| l.starts_with('-')).count();
    Ok(match there {
        0 => String::new(),
        _ => format!(
            ", though {there} of its {all} commit{} {} in {} already",
            if all == 1 { "" } else { "s" },
            if there == 1 { "is" } else { "are" },
            short(main)
        ),
    })
}

/// A ref's short name: `origin/main` for refs/remotes/origin/main.
fn short(name: &str) -> &str {
    name.strip_prefix("refs/remotes/")
        .or_else(|| name.strip_prefix("refs/heads/"))
        .unwrap_or(name)
}

/// Your lane's branch, beside the agent's being deleted.
#[derive(Debug, Clone, PartialEq)]
pub enum YourLane {
    /// There's none.
    None,
    /// It goes too: the agent's has all of it, or another of your branches does.
    Goes,
    /// It has this many commits nowhere else: it stays, unless you say.
    Only(usize),
}

/// What deleting a thread's branch deletes: the agent's lane's, your fetched copy of it, your
/// lane's as `your_lane` says, your own branches of it that are no further on than a head deleted
/// (lanes::yours_of, remnants.rs), and its curate review, if it has one.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub branch: String,
    /// The lanes' refs and the commits they're at: the agent's first, then yours if it's to go.
    pub lanes: Vec<(String, String)>,
    pub your_lane: YourLane,
    /// Your lane's ref and commit, if you have one.
    pub yours: Option<(String, String)>,
    /// Your branches of it, by name, that go with it.
    pub locals: Vec<String>,
    pub review: Option<crate::remnants::Review>,
    /// What the agent's was before each push that rewrote or deleted it: the refs and commits.
    pub versions: Vec<(String, String)>,
}

impl Plan {
    /// The plan for `branch` of `thread`, at `out` in the agent's lane and `in_` in yours, with
    /// `versions` the agent's earlier ones (lanes::versions), and `of` your branches and reviews of
    /// it (Remnants::of_thread's).
    pub fn new(
        repo: &Repo,
        thread: &str,
        branch: &str,
        out: Option<&str>,
        in_: Option<&str>,
        versions: &[(u64, String)],
        of: &crate::remnants::Remnants,
    ) -> Plan {
        let path = Some(repo.path.as_path());
        let lane = |direction: &str| {
            format!(
                "refs/namespaces/{}/refs/heads/{branch}",
                lanes::namespace(thread, direction)
            )
        };
        let contains = |head: &str, commit: &str| {
            head == commit
                || crate::git::succeeds(&["merge-base", "--is-ancestor", commit, head], path)
        };
        let mine: Vec<&crate::remnants::Local> = of
            .locals
            .iter()
            .filter(|l| l.of.as_ref().is_some_and(|o| o.branch == branch))
            .collect();
        let mut lanes = Vec::new();
        if let Some(out) = out {
            lanes.push((lane(lanes::OUT), out.to_string()));
        }
        let yours = in_.map(|i| (lane(lanes::IN), i.to_string()));
        // The agent's versions go with it: what it was before each rewrite, and, if it deleted
        // it, all there is of it.
        let prefix = lanes::versions_prefix(&lanes::namespace(thread, lanes::OUT), branch);
        let versions: Vec<(String, String)> = versions
            .iter()
            .map(|(n, commit)| (format!("{prefix}{n}"), commit.clone()))
            .collect();
        let agents = out.or(versions.last().map(|(_, c)| c.as_str()));
        // Yours goes if the agent's has it, or if, the agent's and your branches of it that it
        // has gone, another ref still does (a branch of yours you pushed it from, say). With no
        // agent's, D isn't offered: yours is all there is to delete.
        let your_lane = match (agents, in_) {
            (_, None) => YourLane::None,
            (None, Some(_)) => YourLane::Goes,
            (Some(o), Some(i)) if contains(o, i) => YourLane::Goes,
            (Some(o), Some(_)) => {
                let going: Vec<String> = mine
                    .iter()
                    .filter(|l| contains(o, &l.commit))
                    .map(|l| format!("refs/heads/{}", l.name))
                    .chain([lane(lanes::OUT), self::fetched(thread, branch)])
                    .chain(versions.iter().map(|(r, _)| r.clone()))
                    .collect();
                let going: Vec<&str> = going.iter().map(String::as_str).collect();
                match crate::remnants::only_on(&repo.path, &lane(lanes::IN), &going) {
                    Ok(0) => YourLane::Goes,
                    Ok(n) => YourLane::Only(n),
                    Err(_) => YourLane::Only(0),
                }
            }
        };
        if your_lane == YourLane::Goes {
            lanes.extend(yours.clone());
        }
        let locals = mine
            .iter()
            .filter(|l| {
                lanes
                    .iter()
                    .chain(&versions)
                    .any(|(_, head)| contains(head, &l.commit))
            })
            .map(|l| l.name.clone())
            .collect();
        let review = of
            .reviews
            .iter()
            .find(|r| r.of.as_ref().is_some_and(|o| o.branch == branch))
            .cloned();
        Plan {
            branch: branch.into(),
            lanes,
            your_lane,
            yours,
            locals,
            review,
            versions,
        }
    }

    /// The plan for `branch` of `thread` as the repo has it now.
    pub fn read(repo: &Repo, thread: &str, branch: &str) -> Result<Plan, String> {
        let path = Some(repo.path.as_path());
        let head = |direction: &str| {
            let refname = format!(
                "refs/namespaces/{}/refs/heads/{branch}",
                lanes::namespace(thread, direction)
            );
            git(&["rev-parse", "-q", "--verify", &refname], path)
                .ok()
                .map(|c| c.trim().to_string())
        };
        let (out, in_) = (head(lanes::OUT), head(lanes::IN));
        let names = vec![branch.to_string()];
        let of = crate::remnants::Remnants::read(&repo.path)?.of_thread(thread, &names);
        let versions = lanes::versions(&repo.path, thread)?
            .remove(branch)
            .unwrap_or_default();
        Ok(Plan::new(
            repo,
            thread,
            branch,
            out.as_deref(),
            in_.as_deref(),
            &versions,
            &of,
        ))
    }

    /// The walk for the size of what it frees: what no ref has but those it deletes (the review's
    /// left out, which has its own row's worth), at the next gc.
    pub fn walk(&self, repo: &Repo, thread: &str) -> crate::sizes::Walk {
        let deleted = self.lanes.iter().chain(&self.versions);
        let mut excluded: Vec<String> = deleted.clone().map(|(r, _)| r.clone()).collect();
        excluded.push(fetched(thread, &self.branch));
        excluded.extend(self.locals.iter().map(|l| format!("refs/heads/{l}")));
        crate::sizes::Walk::Git {
            repo: repo.path.clone(),
            revs: deleted.map(|(_, c)| c.clone()).collect(),
            excluded,
        }
    }
}

/// Your fetched copy of the thread's branch: refs/remotes/bottle/<thread>/<branch>.
fn fetched(thread: &str, branch: &str) -> String {
    format!("refs/remotes/{}/{branch}", lanes::remote_name(thread))
}

/// What deleting a thread's branch deleted beside the agent's.
#[derive(Debug, Default, PartialEq)]
pub struct Deleted {
    pub your_lane: bool,
    pub yours: Vec<String>,
    pub review: bool,
}

/// Delete `thread`'s branch as `plan` says, and your lane's too if `your_lane` (when it has
/// commits nowhere else, and you've said to), as curate's integrate does with the agent's: the
/// agent's own copy in its bottle is left as it is. Your branches checked out stay (git won't).
pub fn delete_branch(
    repo: &Repo,
    thread: &str,
    plan: &Plan,
    your_lane: bool,
) -> Result<Deleted, String> {
    let path = Some(repo.path.as_path());
    let mut lanes = plan.lanes.clone();
    if your_lane && matches!(plan.your_lane, YourLane::Only(_)) {
        lanes.extend(plan.yours.clone());
    }
    for (refname, commit) in lanes.iter().chain(&plan.versions) {
        git(&["update-ref", "-d", refname, commit], path)?;
    }
    let _ = crate::git::succeeds(&["update-ref", "-d", &fetched(thread, &plan.branch)], path);
    let mut deleted = Deleted {
        your_lane: lanes
            .iter()
            .any(|(r, _)| Some(r) == plan.yours.as_ref().map(|y| &y.0)),
        ..Deleted::default()
    };
    if let Some(review) = &plan.review {
        drop_review(repo, review)?;
        deleted.review = true;
    }
    for name in &plan.locals {
        if crate::git::succeeds(&["branch", "-D", name], path) {
            deleted.yours.push(name.clone());
        }
    }
    crate::log::log!(
        "threads",
        "{thread}: deleted branch {}: {deleted:?}",
        plan.branch
    );
    Ok(deleted)
}

/// Drop curate's `review` (`curate drop --id`), and its clean line, which curate keeps when it has
/// commits nothing else does: asked about already.
pub fn drop_review(repo: &Repo, review: &crate::remnants::Review) -> Result<(), String> {
    let out = std::process::Command::new(crate::review::curate())
        .args(["drop", "--id", &review.id])
        .current_dir(&repo.path)
        .output()
        .map_err(|e| format!("{}: {e}", crate::review::curate()))?;
    if !out.status.success() {
        return Err(format!(
            "curate drop: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let path = Some(repo.path.as_path());
    if crate::git::succeeds(&["rev-parse", "-q", "--verify", &review.clean], path) {
        let short = review
            .clean
            .strip_prefix("refs/heads/")
            .unwrap_or(&review.clean);
        git(&["branch", "-D", short], path)?;
    }
    Ok(())
}

/// The notes deleted threads left in `repo`, by name: a thread's directory with notes and no
/// thread.
pub fn left_notes(repo: &Repo) -> Vec<(String, PathBuf)> {
    let mut found: Vec<(String, PathBuf)> = fs::read_dir(repo.directory())
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = notes_dir(repo, &name);
            // An archived thread's are its own, still.
            (is_name(&name)
                && path.join(".git").exists()
                && store::current_slot(&directory(repo, &name)).is_none())
            .then_some((name, path))
        })
        .collect();
    found.sort();
    found
}

/// Delete the notes deleted thread `name` left in `repo`, and its directory with them. Refused if
/// there's a thread of the name again: they're its.
pub fn delete_left_notes(repo: &Repo, name: &str) -> Result<(), String> {
    if store::current_slot(&directory(repo, name)).is_some() {
        return Err(format!("{name} is a thread again, and its notes are its"));
    }
    let notes = notes_dir(repo, name);
    fs::remove_dir_all(&notes).map_err(|e| format!("{}: {e}", notes.display()))?;
    let dir = directory(repo, name);
    // Gone with them, unless something else is there.
    let _ = fs::remove_dir(&dir);
    crate::log::log!("threads", "{name}: its notes deleted");
    Ok(())
}

pub(super) fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}
