//! Pausing a thread (its work and Claude's kept in a snapshot, its bottle deleted) and resuming it.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use crate::addresses;
use crate::bottles::State;
use crate::engine::Engine;
use crate::repos::Repo;
use crate::snapshots;
use crate::store::{self, Content};
use crate::task::Task;

use super::checkouts::{
    Checkout, Working, archive_at, checkouts, gone, paths, register_lanes, say_gone, working,
};
use super::lifecycle::{bottle_mounts, make_bottle, workdir};
use super::others::{moved_command, with_others};
use super::sessions::{sh, stop_sessions};
use super::sidecar::delete_sidecar;
use super::state::state_of;
use super::{Thread, directory, lock, save, snapshot};

/// Lists a workspace's own branches and whether it has uncommitted changes, one per line,
/// tab-separated so a name is never split.
pub fn work_script(workspace: &str) -> String {
    let workspace = crate::shell::quote(workspace);
    format!(
        "cd {workspace} 2>/dev/null && git rev-parse --git-dir >/dev/null 2>&1 || exit 0
git for-each-ref --format='%(refname:short)%09%(objectname)' refs/heads
git symbolic-ref -q HEAD >/dev/null || printf '(detached HEAD)\\t%s\\n' \"$(git rev-parse HEAD)\"
changed=$(git status --porcelain) && [ -z \"$changed\" ] || printf '(uncommitted changes)\\n'
"
    )
}

/// Snapshot the thread and delete its bottle: everything but its running processes is kept.
///
/// With `ask`, its agent is asked first to get ready, and the snapshot waits for it to say it is
/// (interrupt); unless it's done nothing since its last snapshot (activity::quiet_since), when it
/// was ready, and is still. The sessions are stopped then, and waited for, so Claude has written its
/// conversation out. Nothing is deleted until both archives are in the thread's slot and read back
/// whole; if anything fails before that, the bottle is left as it is.
pub fn pause(engine: &Engine, repo: &Repo, thread: &Thread, ask: bool) -> Result<(), String> {
    ready(engine, repo, thread)?;
    let quiet = super::snapshot_taken(repo, thread).is_some_and(|t| {
        crate::activity::quiet_since(&thread.bottle, UNIX_EPOCH + Duration::from_secs_f64(t))
    });
    if ask && quiet {
        crate::log::log!(
            "threads",
            "{}: its agent's done nothing since its last snapshot: not asked again",
            thread.name
        );
    } else if ask {
        interrupt(engine, repo, thread)?;
    }
    // Not held while its agent gets ready, which can take a while: so it's as it is now from here.
    let (held, thread) = &lock::take(engine.task(), repo, thread, "paused")?;
    engine.forget(&[thread.bottle.clone(), thread.sidecar_bottle()]);
    ready(engine, repo, thread)?;
    stop_sessions(engine, thread)?;
    take(held, engine, repo, thread, Take::Whole)?;
    // Snapshotted: the pause is made, and what's left of it is done, interrupted or not.
    let undoing = engine.undoing();
    undoing.delete(&thread.bottle)?;
    delete_sidecar(&undoing, thread)?;
    crate::log::log!("threads", "{}: paused", thread.name);
    Ok(())
}

/// The thread's bottle running, for a pause to snapshot; refused if it has none.
fn ready(engine: &Engine, repo: &Repo, thread: &Thread) -> Result<(), String> {
    let state = state_of(engine, repo, thread)?;
    if state == State::Paused {
        return Err(format!(
            "thread {name} is already paused; `bottle claude {name}` resumes it",
            name = thread.name
        ));
    }
    if state == State::Missing {
        return Err(format!(
            "thread {}'s bottle, {}, is gone; there's nothing to pause",
            thread.name, thread.bottle
        ));
    }
    if state != State::Running {
        say_gone(engine.task(), repo, thread);
        engine.start(&thread.bottle)?;
    }
    Ok(())
}

/// Pause every thread running on runner `name`, of every repo bottle knows and the broker's, each
/// asking its agent first, all at once: their names. One that fails is said, and fails the whole,
/// once all are done.
pub fn pause_on(task: &Task, name: &str) -> Result<Vec<String>, String> {
    let there = crate::bottles::on(name)?;
    let mut running = Vec::new();
    for repo in crate::repos::known()
        .into_iter()
        .chain([crate::broker::repo()])
    {
        let on: Vec<Thread> = super::all(&repo)?
            .into_iter()
            .filter(|t| there.contains(&t.bottle))
            .collect();
        let states = super::states(&Engine::new(task.clone()), &repo, &on)?;
        running.extend(
            on.into_iter()
                .filter(|t| states[&t.name].status.state == State::Running)
                .map(|t| (repo.clone(), t)),
        );
    }
    let paused: Vec<Result<String, String>> = std::thread::scope(|scope| {
        let pausing: Vec<_> = running
            .iter()
            .map(|(repo, thread)| {
                scope.spawn(move || {
                    // An engine of its own: one keeps what it learns in cells, for one thread.
                    let engine = Engine::new(task.clone());
                    pause(&engine, repo, thread, true)
                        .map(|()| thread.name.clone())
                        .map_err(|e| format!("couldn't pause thread {}: {e}", thread.name))
                })
            })
            .collect();
        pausing.into_iter().map(|p| p.join().unwrap()).collect()
    });
    let failed: Vec<String> = paused.iter().filter_map(|p| p.clone().err()).collect();
    if !failed.is_empty() {
        return Err(failed.join("; "));
    }
    Ok(paused.into_iter().filter_map(Result::ok).collect())
}

/// Snapshot the running thread and keep its bottle, as bottle serve does when the agent's been quiet
/// a while (idle.rs). Returns whether it was taken. The agent isn't asked, since the bottle
/// is kept and what only its context holds isn't lost. With `check`, it's put off while the bottle
/// is busy (busy.rs), so it doesn't disturb a benchmark, say. Its archives are made at the lowest
/// CPU and I/O priority, and leave out untracked files over MAX_UNTRACKED (Take::Light). Claude
/// goes on running. Its archive is taken last, so whatever it writes as it finishes a turn has the
/// most time to be written, and it's tried again if tar saw it change (archive_claude).
///
/// It's put off too while something else is being done to the thread, or if its bottle isn't running,
/// as a command run in one that's stopped starts it. The thread's lock is held as the snapshot's taken,
/// and only for each look at whether the bottle's busy, not between them.
pub fn snapshot_idle(
    engine: &Engine,
    repo: &Repo,
    thread: &Thread,
    check: bool,
) -> Result<bool, String> {
    let put_off = |why: &str| {
        crate::log::log!("threads", "{}: {why}, its snapshot put off", thread.name);
        Ok(false)
    };
    if check {
        match is_busy(engine, repo, thread) {
            Ok(false) => {}
            Ok(true) => return put_off("busy"),
            Err(Look::NotNow(why)) => return put_off(why),
            Err(Look::Failed(e)) => return Err(e),
        }
    }
    let (held, thread) = &match hold_running(engine, repo, thread) {
        Ok(held) => held,
        Err(Look::NotNow(why)) => return put_off(why),
        Err(Look::Failed(e)) => return Err(e),
    };
    take(held, engine, repo, thread, Take::Light)?;
    crate::log::log!("threads", "{}: snapshotted, idle", thread.name);
    Ok(true)
}

/// Why an idle snapshot can't look in the thread's bottle: not now, or it failed.
enum Look {
    NotNow(&'static str),
    Failed(String),
}

impl From<String> for Look {
    fn from(e: String) -> Look {
        Look::Failed(e)
    }
}

/// The thread's lock and the thread as it is, its bottle running, for an idle snapshot.
fn hold_running(
    engine: &Engine,
    repo: &Repo,
    thread: &Thread,
) -> Result<(lock::Held, Thread), Look> {
    let Some((held, thread)) = lock::try_take(repo, thread, "snapshotted")? else {
        return Err(Look::NotNow("something else is being done to it"));
    };
    engine.forget(std::slice::from_ref(&thread.bottle));
    if state_of(engine, repo, &thread)? != State::Running {
        return Err(Look::NotNow("not running"));
    }
    Ok((held, thread))
}

/// Whether the thread's bottle is busy (busy.rs), its /proc/stat read through exec.
fn is_busy(engine: &Engine, repo: &Repo, thread: &Thread) -> Result<bool, Look> {
    let read = || -> Result<String, Look> {
        let _held = hold_running(engine, repo, thread)?;
        let argv = ["cat".to_string(), "/proc/stat".to_string()];
        Ok(engine.run(&thread.bottle, &argv, None, true)?.stdout)
    };
    super::busy::busy(read, || std::thread::sleep(super::busy::sample()))
}

/// An untracked file bigger than this, 8 MiB, is left out of an idle snapshot. It's data, a
/// download, or a build, rather than the work itself, and the bottle it's in is kept.
pub const MAX_UNTRACKED: u64 = 8 << 20;

/// How a snapshot's archives are made.
#[derive(Clone, Copy)]
enum Take {
    /// A pause's, with every file and as fast as it can be, since the bottle's then deleted.
    Whole,
    /// An idle snapshot's, with untracked files up to MAX_UNTRACKED, at the lowest priority.
    Light,
}

impl Take {
    /// `script`, to run in the bottle as this takes it.
    fn sh(self, script: String) -> Vec<String> {
        match self {
            Take::Whole => sh(script),
            // If renice or ionice is missing or refused, it runs as fast as it can.
            Take::Light => sh(format!(
                "renice -n 19 -p $$ >/dev/null 2>&1\nionice -c 3 -p $$ >/dev/null 2>&1\n{script}"
            )),
        }
    }

    /// The largest untracked file kept, if there's a limit.
    fn max(self) -> Option<u64> {
        match self {
            Take::Whole => None,
            Take::Light => Some(MAX_UNTRACKED),
        }
    }
}

/// Archive the thread's mounts, then what's unpushed, then Claude's, into a new slot of its, in
/// place of the snapshot before only once all are read back whole.
fn take(
    held: &lock::Held,
    engine: &Engine,
    repo: &Repo,
    thread: &Thread,
    how: Take,
) -> Result<(), String> {
    let staging = store::staging(&directory(repo, &thread.name))?;
    let saved = (|| -> Result<(), String> {
        // What the snapshot before had for each checkout: replaced, or else gone, so nothing is left
        // from an older snapshot.
        let older: Vec<String> = store::current_slot(&directory(repo, &thread.name))
            .and_then(|slot| fs::read_dir(slot).ok())
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| snapshots::is_a_checkouts(name))
            .collect();
        let mut taken: Vec<(String, PathBuf)> = Vec::new();
        let ours = checkouts(repo, thread);
        let mounted = bottle_mounts(engine, repo, thread)?;
        // Another repo its bottle was made without, as it wasn't there: what the snapshot before has
        // of it is still all there is of what was only in the bottle, so it's kept.
        let kept: Vec<String> = working(repo, thread)
            .into_iter()
            .filter(|one| one.other && !mounted.contains(&one.path))
            .flat_map(|one| [one.archive, one.work])
            .collect();
        for path in mounted {
            let Some(name) = archive_at(&ours, &path) else {
                crate::log::log!(
                    "threads",
                    "{}: its bottle's {path} isn't one of the thread's checkouts, so the snapshot doesn't keep it",
                    thread.name
                );
                continue;
            };
            let archive = staging.join(name);
            engine.run_to_file(
                &thread.bottle,
                &how.sh(snapshots::workspace_out(&path, how.max())),
                &archive,
            )?;
            snapshots::check(&archive)?;
            taken.push((name.to_string(), archive));
        }
        for one in working_in(engine, repo, thread)? {
            let found = staging.join(&one.work);
            engine.run_to_file(&thread.bottle, &how.sh(work_script(&one.path)), &found)?;
            taken.push((one.work, found));
        }
        let mut archived: Vec<(&str, Content)> = older
            .iter()
            .filter(|name| !taken.iter().any(|(t, _)| t == *name) && !kept.contains(name))
            .map(|name| (name.as_str(), Content::Leave))
            .collect();
        archived.extend(
            taken
                .iter()
                .map(|(name, file)| (name.as_str(), Content::Move(file.clone()))),
        );
        let claude = staging.join(snapshots::CLAUDE_ARCHIVE);
        archive_claude(engine, thread, &claude, how)?;
        snapshots::check(&claude)?;
        archived.push((snapshots::CLAUDE_ARCHIVE, Content::Move(claude)));
        save(held, repo, thread, archived)
    })();
    let _ = fs::remove_dir_all(&staging);
    saved
}

/// The repos the thread works in, as its bottle has them: its own is the bottle's first mount, which
/// a bottle made before may have elsewhere. Not another its bottle was made without.
fn working_in(engine: &Engine, repo: &Repo, thread: &Thread) -> Result<Vec<Working>, String> {
    let mounted = bottle_mounts(engine, repo, thread)?;
    let mut all = working(repo, thread);
    all.retain(|one| !one.other || mounted.contains(&one.path));
    if let Some(own) = all.first_mut() {
        own.path = workdir(engine, repo, thread)?;
    }
    Ok(all)
}

/// How many times Claude's archive is tried, and how long apart.
const CLAUDE_TRIES: u32 = 4;
const CLAUDE_RETRY: Duration = Duration::from_secs(2);

/// Claude's archive, in `path`. Claude may still be writing its transcript as tar reads it, as it
/// finishes the turn that answered a pause's ask, or one begun during an idle snapshot. tar then
/// exits 1 ("file changed as we read it"), so that's tried again a little later, a few times. Any
/// other failure isn't.
fn archive_claude(engine: &Engine, thread: &Thread, path: &Path, how: Take) -> Result<(), String> {
    let mut tried = 1;
    loop {
        match engine.run_to_file(&thread.bottle, &how.sh(snapshots::claude_out()), path) {
            Err(e) if e.code == Some(1) && tried < CLAUDE_TRIES => {
                crate::log::log!(
                    "threads",
                    "{}: Claude's archive failed, trying again: {e}",
                    thread.name
                );
                std::thread::sleep(CLAUDE_RETRY);
                tried += 1;
            }
            done => return done.map_err(String::from),
        }
    }
}

/// What the agent is told when a pause asks it to get ready for a snapshot (BOTTLE.md says what one
/// is, and what to do).
fn interrupt_text(repo: &Repo, thread: &Thread) -> String {
    let mut there = checkouts(repo, thread);
    there.retain(Checkout::is_there);
    let kept: Vec<String> = paths(&there).iter().map(|p| format!("`{p}`")).collect();
    let last = match super::snapshot_size(repo, thread) {
        Some(size) => format!(
            "The last snapshot of this thread took {}.",
            crate::units::human_size(size)
        ),
        None => "This thread has no snapshot yet.".into(),
    };
    format!(
        "Snapshot interrupt: the user is pausing this thread. Get ready for the snapshot \
         (BOTTLE.md, \"Snapshots and pauses\"), then reply `snapshot` to this message's from: the \
         pause waits for it. It keeps {}, all but ignored files, and your conversation and memory. \
         {last}",
        kept.join(" and ")
    )
}

/// Ask the thread's agent to get ready for a pause's snapshot, and wait for it to answer
/// `snapshot`. Its answers come from bottle serve, which forwards what the bottle says to the
/// snapshot address while this listens, and refuses it otherwise. One with no session to take the
/// event (Claude isn't running), or no channel to send it by, isn't asked: there's no one to get
/// ready, and it's as good as ready.
///
/// It waits as long as it takes. Ctrl-C stops waiting, and the pause. The agent's other answers
/// are shown, and waited past.
fn interrupt(engine: &Engine, repo: &Repo, thread: &Thread) -> Result<(), String> {
    // Listening before it's asked: an answer can't come too soon.
    let mut listening = engine.listen(&thread.bottle)?;
    let from = addresses::address(addresses::SNAPSHOT, &thread.bottle)
        .map_err(|e| format!("couldn't ask: {e}"))?;
    let sent = engine.run(
        &thread.bottle,
        &addresses::send(&from, 10),
        Some(&interrupt_text(repo, thread)),
        false,
    )?;
    if sent.code != 0 {
        let because = if sent.code == addresses::NOT_TAKEN {
            "no Claude session took the message".to_string()
        } else {
            format!("its channel didn't take the message: exit {}", sent.code)
        };
        crate::task::say!(
            engine.task(),
            "threads",
            "bottle: {}'s agent wasn't asked to get ready ({because}): snapshotting it as it is",
            thread.name
        );
        return Ok(());
    }
    crate::task::say!(
        engine.task(),
        "threads",
        "Asked {}'s agent to get ready for the snapshot; waiting for it to reply (Ctrl-C stops \
         the pause; `bottle pause --force` doesn't ask)...",
        thread.name
    );
    loop {
        engine.task().check()?;
        let Some(answer) = listening.next(Duration::from_millis(200))? else {
            continue;
        };
        let ready = answer
            .trim()
            .trim_matches('`')
            .eq_ignore_ascii_case("snapshot");
        if ready {
            crate::task::say!(
                engine.task(),
                "threads",
                "{}'s agent is ready.",
                thread.name
            );
            return Ok(());
        }
        crate::task::say!(
            engine.task(),
            "threads",
            "{}'s agent says: {}\n(still waiting for `snapshot`)",
            thread.name,
            answer.trim()
        );
    }
}

/// A new bottle for a paused thread, with its snapshot restored; on any failure, still paused.
///
/// If another repo it works in isn't there, it's refused, unless with `force`: it goes on without
/// that one then, and what the snapshot has of it is kept until a bottle has it again (take).
pub(super) fn resume(
    held: &lock::Held,
    engine: &Engine,
    repo: &Repo,
    thread: &Thread,
    force: bool,
) -> Result<(), String> {
    for one in gone(repo, thread) {
        if force {
            crate::task::say!(
                engine.task(),
                "threads",
                "bottle: {}'s {} is left out, as its repo, {}, isn't there. What the snapshot has of \
                 it is kept, and is back once the repo is, when the thread is next paused and resumed",
                thread.name,
                one.path,
                one.repo.display()
            );
            continue;
        }
        return Err(format!(
            "thread {name} works in {path} too, and its repo, {repo}, isn't there. Put it back, say \
             where it is now (`{moved}`), or go on without it, what the snapshot has of it kept: `bottle claude {name} --force`",
            name = thread.name,
            path = one.path,
            repo = one.repo.display(),
            moved = moved_command(
                repo,
                thread,
                one.path.rsplit('/').next().unwrap_or_default()
            )?
        ));
    }
    // Saved before the bottle's made: having a repo that no snapshot has yet is nothing to undo.
    let has = with_others(engine.task(), repo, thread, false)?;
    if has != *thread {
        save(held, repo, &has, Vec::new())?;
    }
    let thread = &has;
    let slot = snapshot(repo, thread).unwrap();
    if !thread.broker {
        register_lanes(repo, thread)?; // repairs them, if they were edited meanwhile
    }
    // A snapshot of a bottle that hadn't the mount (one from before notes) has nothing of it to
    // restore: it's checked out afresh.
    let restored: Vec<String> = checkouts(repo, thread)
        .into_iter()
        .filter(|c| c.is_there() && slot.join(&c.archive).exists())
        .map(|c| c.path)
        .collect();
    make_bottle(held, engine, repo, thread, &restored)?;
    let done = (|| -> Result<(), String> {
        for checkout in checkouts(repo, thread)
            .into_iter()
            .filter(Checkout::is_there)
        {
            let (path, archive) = (&checkout.path, slot.join(&checkout.archive));
            if restored.contains(path) {
                engine.task().step(&format!("Restoring {path}"), || {
                    engine.run_from_file(
                        &thread.bottle,
                        &sh(snapshots::workspace_in(path)),
                        &archive,
                    )
                })?;
            }
        }
        // Where this bottle has each mount's objects and remotes: an older snapshot's checkout had
        // them elsewhere.
        let row = engine
            .status(std::slice::from_ref(&thread.bottle))?
            .remove(&thread.bottle)
            .unwrap();
        for mount in row.bottle.iter().flat_map(|b| &b.mounts) {
            let urls: BTreeMap<String, String> = mount
                .remotes
                .iter()
                .map(|r| (r.name.clone(), mount.url(&r.name)))
                .collect();
            let mut script = snapshots::repoint(&mount.path, mount.objects.as_deref(), &urls);
            // What it tracks, which a snapshot from before it did lacks.
            if let Some(tracking) = crate::bottles::tracks(
                &mount.path,
                mount.branch.as_deref(),
                mount.tracks.as_deref(),
            ) {
                script = format!("{script}\n{tracking}");
            }
            // Both in one step, shown: either may take a while in a big repo.
            let rebuilt = engine
                .task()
                .step(&format!("Rebuilding {}", mount.path), || {
                    engine
                        .task()
                        .step(&format!("Pointing {} at its objects", mount.path), || {
                            engine.run(&thread.bottle, &sh(script), None, true)
                        })?;
                    // Then what the archive left to the index, from those objects.
                    engine
                        .task()
                        .step(&format!("Rebuilding {}'s index", mount.path), || {
                            engine.run(
                                &thread.bottle,
                                &sh(snapshots::rebuild(&mount.path)),
                                None,
                                true,
                            )
                        })
                })?;
            crate::timing::inside(&rebuilt.stdout);
        }
        engine.task().step("Restoring Claude's conversation", || {
            engine.run_from_file(
                &thread.bottle,
                &sh(snapshots::CLAUDE_IN),
                &slot.join(snapshots::CLAUDE_ARCHIVE),
            )
        })?;
        Ok(())
    })();
    if let Err(e) = done {
        let engine = engine.undoing();
        let _ = engine.delete(&thread.bottle);
        let _ = delete_sidecar(&engine, thread);
        return Err(e);
    }
    crate::log::log!("threads", "{}: resumed", thread.name);
    Ok(())
}

/// What deleting the thread would lose, for the user to read first.
///
/// In each repo it works in: branches in its lane that aren't on the user's branches or origin's, and
/// work that never reached the lane, read from the bottle, which is started if it's stopped, or from a paused thread's
/// snapshot. And its notes, if there's anything in them, and its disks, and its sidecar's, each with
/// everything on it.
pub fn losses(engine: &Engine, repo: &Repo, thread: &Thread) -> Result<Vec<String>, String> {
    if thread.broker {
        return Ok(Vec::new()); // no lane in a repo of yours, and its notes stay where they are
    }
    // Its disks, whatever its bottle's state.
    let mut lost = super::disks::losses(engine.task(), repo, thread)?;
    let notes = super::notes_dir(repo, &thread.name);
    if notes.exists() && !crate::notes::is_empty(&notes) {
        lost.push(format!("its notes, in {}", notes.display()));
    }
    // One that isn't there keeps what was pushed to it: its lane can't be deleted either.
    for one in working(repo, thread).into_iter().filter(Working::is_there) {
        lost.extend(one.lane.unintegrated(&one.repo)?.into_iter().map(|branch| {
            format!(
                "{}: pushed, but not on your branches or origin's",
                one.name(&branch)
            )
        }));
    }
    let state = state_of(engine, repo, thread)?;
    if state == State::Missing {
        return Ok(lost);
    }
    if state == State::Paused {
        lost.extend(unpushed_in_snapshot(repo, thread, &[])?);
        return Ok(lost);
    }
    // Another repo its bottle was made without is still in its snapshot.
    let mounted = bottle_mounts(engine, repo, thread)?;
    if working(repo, thread)
        .iter()
        .any(|one| one.other && !mounted.contains(&one.path))
        && snapshot(repo, thread).is_some()
    {
        lost.extend(unpushed_in_snapshot(repo, thread, &mounted)?);
    }
    // A bottle that can't say what's in it (one broken from inside, say) is no reason to keep it:
    // that it couldn't is what's said to lose.
    let asked = (|| {
        if state != State::Running {
            engine.start(&thread.bottle)?;
        }
        working_in(engine, repo, thread)?
            .into_iter()
            .map(|one| {
                let script = sh(work_script(&one.path));
                let found = engine.run(&thread.bottle, &script, None, true)?.stdout;
                Ok((one, found))
            })
            .collect::<Result<Vec<_>, String>>()
    })();
    match asked {
        Ok(found) => {
            for (one, work) in found {
                lost.extend(unpushed(&one, &work, "the bottle")?);
            }
        }
        Err(e) => {
            engine.task().check()?;
            lost.push(format!(
                "whatever is in the bottle, which couldn't be asked what it has ({e})"
            ));
        }
    }
    Ok(lost)
}

/// What the thread's snapshot has, in each repo it works in, that its lane there doesn't: as the
/// bottle saw it at pause, since the snapshot itself is never opened here (see snapshots.rs). Not in
/// those checked out at `but`, which its bottle has.
pub(super) fn unpushed_in_snapshot(
    repo: &Repo,
    thread: &Thread,
    but: &[String],
) -> Result<Vec<String>, String> {
    let slot = snapshot(repo, thread).unwrap();
    let mut lost = Vec::new();
    for (n, one) in working(repo, thread).into_iter().enumerate() {
        // The first is its own, which any bottle has, one made before maybe elsewhere.
        if !but.is_empty() && (n == 0 || but.contains(&one.path)) {
            continue;
        }
        // A snapshot from before the thread had the repo has nothing of it.
        if one.other && !slot.join(&one.archive).exists() {
            continue;
        }
        let path = slot.join(&one.work);
        let work = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        lost.extend(unpushed(&one, &work, "the snapshot")?);
    }
    Ok(lost)
}

/// What `work` (work_script's, of a checkout of `one`) has that the lane there doesn't: its branches
/// never pushed, and its uncommitted changes, said to be in `place`. All of it, if its repo isn't
/// there to say.
pub(super) fn unpushed(one: &Working, work: &str, place: &str) -> Result<Vec<String>, String> {
    if !one.is_there() {
        return Ok(vec![format!(
            "whatever was never pushed in {}, in {place}: its repo, {}, isn't there to compare it with",
            one.path,
            one.repo.display()
        )]);
    }
    let (mut tips, mut dirty) = (BTreeMap::new(), false);
    for line in work.lines() {
        let (branch, commit) = line.split_once('\t').unwrap_or((line, ""));
        if branch == "(uncommitted changes)" {
            dirty = true;
        } else if !commit.is_empty() {
            tips.insert(branch.to_string(), commit.to_string());
        }
    }
    let mut lost: Vec<String> = one
        .lane
        .unsaved(&one.repo, &tips)?
        .into_iter()
        .map(|branch| format!("{}: in {place}, never pushed", one.name(&branch)))
        .collect();
    if dirty {
        let changes = one.name("uncommitted changes");
        lost.push(if one.other {
            format!("{changes}, in {place}")
        } else {
            format!("{changes} in {place}")
        });
    }
    Ok(lost)
}
