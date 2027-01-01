//! Pausing a thread (its work and its agents' kept in a snapshot, its bottle deleted) and resuming it.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use crate::addresses;
use crate::bottles::State;
use crate::engine::Engine;
use crate::features::Agent;
use crate::snapshots;
use crate::store::{self, Content};
use crate::task::Task;
use crate::zones::Zone;

use super::agent::agents_in;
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
/// was ready, and is still. The sessions are stopped then, and waited for, so its agent has written its
/// conversation out. Nothing is deleted until the archives are in the thread's slot and read back
/// whole; if anything fails before that, the bottle is left as it is. What the agent did to get ready
/// doesn't count as its last work (activity::restore).
pub fn pause(engine: &Engine, zone: &Zone, thread: &Thread, ask: bool) -> Result<(), String> {
    ready(engine, zone, thread)?;
    let worked = crate::activity::last(&thread.bottle);
    let quiet = super::snapshot_taken(zone, thread).is_some_and(|t| {
        crate::activity::quiet_since(&thread.bottle, UNIX_EPOCH + Duration::from_secs_f64(t))
    });
    if ask && quiet {
        crate::log::log!(
            "threads",
            "{}: its agent's done nothing since its last snapshot: not asked again",
            thread.name
        );
    } else if ask {
        interrupt(engine, zone, thread)?;
    }
    // Not held while its agent gets ready, which can take a while: so it's as it is now from here.
    let (held, thread) = &lock::take(engine.task(), zone, thread, "paused")?;
    engine.forget(&[thread.bottle.clone(), thread.sidecar_bottle()]);
    ready(engine, zone, thread)?;
    stop_sessions(engine, thread)?;
    take(held, engine, zone, thread, Take::Whole)?;
    // Snapshotted: the pause is made, and what's left of it is done, interrupted or not.
    let undoing = engine.undoing();
    undoing.delete(&thread.bottle)?;
    delete_sidecar(&undoing, thread)?;
    crate::activity::restore(&thread.bottle, worked)
        .map_err(|e| format!("{}: {e}", thread.bottle))?;
    crate::log::log!("threads", "{}: paused", thread.name);
    Ok(())
}

/// The thread's bottle running, for a pause to snapshot; refused if it has none.
fn ready(engine: &Engine, zone: &Zone, thread: &Thread) -> Result<(), String> {
    let state = state_of(engine, zone, thread)?;
    if state == State::Paused {
        return Err(format!(
            "thread {name} is already paused; `bottle agent {name}` resumes it",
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
        say_gone(engine.task(), zone, thread);
        engine.start(&thread.bottle)?;
    }
    Ok(())
}

/// Pause every thread running on runner `name`, of every zone bottle knows, each
/// asking its agent first, all at once: their names. One that fails is said, and fails the whole,
/// once all are done.
pub fn pause_on(task: &Task, name: &str) -> Result<Vec<String>, String> {
    let there = crate::bottles::on(name)?;
    let mut running = Vec::new();
    for zone in crate::zones::known() {
        let on: Vec<Thread> = super::all(&zone)?
            .into_iter()
            .filter(|t| there.contains(&t.bottle))
            .collect();
        let states = super::states(&Engine::new(task.clone()), &zone, &on)?;
        running.extend(
            on.into_iter()
                .filter(|t| states[&t.name].status.state == State::Running)
                .map(|t| (zone.clone(), t)),
        );
    }
    let paused: Vec<Result<String, String>> = std::thread::scope(|scope| {
        let pausing: Vec<_> = running
            .iter()
            .map(|(zone, thread)| {
                scope.spawn(move || {
                    // An engine of its own: one keeps what it learns in cells, for one thread.
                    let engine = Engine::new(task.clone());
                    pause(&engine, zone, thread, true)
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
/// CPU and I/O priority, and leave out untracked files over MAX_UNTRACKED (Take::Light). Its agent
/// goes on running, and is archived last, so whatever it writes as it finishes a turn has the
/// most time to be written, and it's tried again if tar saw it change (archive_agent).
///
/// It's put off too while something else is being done to the thread, or if its bottle isn't running,
/// as a command run in one that's stopped starts it. The thread's lock is held as the snapshot's taken,
/// and only for each look at whether the bottle's busy, not between them.
pub fn snapshot_idle(
    engine: &Engine,
    zone: &Zone,
    thread: &Thread,
    check: bool,
) -> Result<bool, String> {
    let put_off = |why: &str| {
        crate::log::log!("threads", "{}: {why}, its snapshot put off", thread.name);
        Ok(false)
    };
    if check {
        match is_busy(engine, zone, thread) {
            Ok(false) => {}
            Ok(true) => return put_off("busy"),
            Err(Look::NotNow(why)) => return put_off(why),
            Err(Look::Failed(e)) => return Err(e),
        }
    }
    let (held, thread) = &match hold_running(engine, zone, thread) {
        Ok(held) => held,
        Err(Look::NotNow(why)) => return put_off(why),
        Err(Look::Failed(e)) => return Err(e),
    };
    take(held, engine, zone, thread, Take::Light)?;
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
    zone: &Zone,
    thread: &Thread,
) -> Result<(lock::Held, Thread), Look> {
    let Some((held, thread)) = lock::try_take(zone, thread, "snapshotted")? else {
        return Err(Look::NotNow("something else is being done to it"));
    };
    engine.forget(std::slice::from_ref(&thread.bottle));
    if state_of(engine, zone, &thread)? != State::Running {
        return Err(Look::NotNow("not running"));
    }
    Ok((held, thread))
}

/// Whether the thread's bottle is busy (busy.rs), its /proc/stat read through exec.
fn is_busy(engine: &Engine, zone: &Zone, thread: &Thread) -> Result<bool, Look> {
    let read = || -> Result<String, Look> {
        let _held = hold_running(engine, zone, thread)?;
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

/// Archive the thread's mounts, then what's unpushed, then its agents', into a new slot of its, in
/// place of the snapshot before only once all are read back whole.
fn take(
    held: &lock::Held,
    engine: &Engine,
    zone: &Zone,
    thread: &Thread,
    how: Take,
) -> Result<(), String> {
    let staging = store::staging(&directory(zone, &thread.name))?;
    let saved = (|| -> Result<(), String> {
        // What the snapshot before had for each checkout: replaced, or else gone, so nothing is left
        // from an older snapshot.
        let older: Vec<String> = store::current_slot(&directory(zone, &thread.name))
            .and_then(|slot| fs::read_dir(slot).ok())
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| snapshots::is_a_checkouts(name))
            .collect();
        let mut taken: Vec<(String, PathBuf)> = Vec::new();
        let ours = checkouts(zone, thread);
        let mounted = bottle_mounts(engine, zone, thread)?;
        // Another repo its bottle was made without, as it wasn't there: what the snapshot before has
        // of it is still all there is of what was only in the bottle, so it's kept.
        let kept: Vec<String> = working(zone, thread)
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
        for one in working_in(engine, zone, thread)? {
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
        // One the bottle hasn't, the slot keeps as it was.
        let mut agents: Vec<(String, PathBuf)> = Vec::new();
        for (id, agent) in agents_in(engine, thread)? {
            let name = snapshots::agent_archive(&id);
            let archive = staging.join(&name);
            archive_agent(engine, thread, &agent, &archive, how)?;
            agents.push((name, archive));
        }
        // Before they're read back: what an agent does from here on, the snapshot hasn't.
        let taken = staging.join(snapshots::TAKEN);
        fs::write(&taken, "").map_err(|e| format!("{}: {e}", taken.display()))?;
        for (_, archive) in &agents {
            snapshots::check(archive)?;
        }
        archived.extend(
            agents
                .iter()
                .map(|(name, file)| (name.as_str(), Content::Move(file.clone()))),
        );
        archived.push((snapshots::TAKEN, Content::Move(taken)));
        save(held, zone, thread, archived)
    })();
    let _ = fs::remove_dir_all(&staging);
    saved
}

/// The repos the thread works in, as its bottle has them: its own is the bottle's first mount, which
/// a bottle made before may have elsewhere. Not another its bottle was made without.
fn working_in(engine: &Engine, zone: &Zone, thread: &Thread) -> Result<Vec<Working>, String> {
    let mounted = bottle_mounts(engine, zone, thread)?;
    let mut all = working(zone, thread);
    all.retain(|one| !one.other || mounted.contains(&one.path));
    if let Some(own) = all.first_mut() {
        own.path = workdir(engine, zone, thread)?;
    }
    Ok(all)
}

/// How many times an agent's archive is tried, and how long apart.
const AGENT_TRIES: u32 = 4;
const AGENT_RETRY: Duration = Duration::from_secs(2);

/// An agent's archive, in `path`. The agent may still be writing its transcript as tar reads it, as it
/// finishes the turn that answered a pause's ask, or one begun during an idle snapshot. tar then
/// exits 1 ("file changed as we read it"), so that's tried again a little later, a few times. Any
/// other failure isn't.
fn archive_agent(
    engine: &Engine,
    thread: &Thread,
    agent: &Agent,
    path: &Path,
    how: Take,
) -> Result<(), String> {
    let mut tried = 1;
    loop {
        let script = how.sh(snapshots::agent_out(&agent.state));
        match engine.run_to_file(&thread.bottle, &script, path) {
            Err(e) if e.code == Some(1) && tried < AGENT_TRIES => {
                crate::log::log!(
                    "threads",
                    "{}: {}'s archive failed, trying again: {e}",
                    thread.name,
                    agent.name
                );
                std::thread::sleep(AGENT_RETRY);
                tried += 1;
            }
            done => return done.map_err(String::from),
        }
    }
}

/// What the agent is told when a pause asks it to get ready for a snapshot (its instructions say what
/// one is, and what to do).
fn interrupt_text(zone: &Zone, thread: &Thread) -> String {
    let mut there = checkouts(zone, thread);
    there.retain(Checkout::is_there);
    let kept: Vec<String> = paths(&there).iter().map(|p| format!("`{p}`")).collect();
    let last = match super::snapshot_size(zone, thread) {
        Some(size) => format!(
            "The last snapshot of this thread took {}.",
            crate::units::human_size(size)
        ),
        None => "This thread has no snapshot yet.".into(),
    };
    format!(
        "Snapshot interrupt: the user is pausing this thread. Get ready for the snapshot \
         (\"Snapshots and pauses\", in your instructions), then reply `snapshot` to this message's from: the \
         pause waits for it. It keeps {}, all but ignored files, and your conversation and memory. \
         {last}",
        kept.join(" and ")
    )
}

/// Ask the thread's agent to get ready for a pause's snapshot, and wait for it to answer
/// `snapshot`. Its answers come from bottle serve, which forwards what the bottle says to the
/// snapshot address while this listens, and refuses it otherwise. One with no session to take the
/// event (it isn't running), or that can't be sent messages (Agent::message), isn't asked: there's no one to get
/// ready, and it's as good as ready.
///
/// It waits as long as it takes. Ctrl-C stops waiting, and the pause. The agent's other answers
/// are shown, and waited past.
fn interrupt(engine: &Engine, zone: &Zone, thread: &Thread) -> Result<(), String> {
    let unasked = |because: &str| {
        crate::task::say!(
            engine.task(),
            "threads",
            "bottle: {}'s agent wasn't asked to get ready ({because}): snapshotting it as it is",
            thread.name
        );
    };
    let agents = agents_in(engine, thread)?;
    let Some(script) = agents.iter().find_map(|(_, agent)| agent.message.as_ref()) else {
        match agents.first() {
            Some((_, agent)) => unasked(&format!("{} can't be sent messages", agent.name)),
            None => unasked("its bottle has none"),
        }
        return Ok(());
    };
    // Listening before it's asked: an answer can't come too soon.
    let mut listening = engine.listen(&thread.bottle)?;
    let from = addresses::address(addresses::SNAPSHOT, &thread.bottle)
        .map_err(|e| format!("couldn't ask: {e}"))?;
    let sent = engine.run(
        &thread.bottle,
        &addresses::send(script, &from, 10),
        Some(&interrupt_text(zone, thread)),
        false,
    )?;
    if sent.code != 0 {
        let because = if sent.code == addresses::NOT_TAKEN {
            "no session took the message".to_string()
        } else {
            format!("it didn't take the message: exit {}", sent.code)
        };
        unasked(&because);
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
    zone: &Zone,
    thread: &Thread,
    force: bool,
) -> Result<(), String> {
    for one in gone(zone, thread) {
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
             where it is now (`{moved}`), or go on without it, what the snapshot has of it kept: `bottle agent {name} --force`",
            name = thread.name,
            path = one.path,
            repo = one.repo.display(),
            moved = moved_command(
                zone,
                thread,
                one.path.rsplit('/').next().unwrap_or_default()
            )?
        ));
    }
    // Saved before the bottle's made: having a repo that no snapshot has yet is nothing to undo.
    let has = with_others(engine.task(), zone, thread, false)?;
    if has != *thread {
        save(held, zone, &has, Vec::new())?;
    }
    let thread = &has;
    let slot = snapshot(zone, thread).unwrap();
    register_lanes(zone, thread)?; // repairs them, if they were edited meanwhile
    // A snapshot of a bottle that hadn't the mount (one from before notes) has nothing of it to
    // restore: it's checked out afresh.
    let restored: Vec<String> = checkouts(zone, thread)
        .into_iter()
        .filter(|c| c.is_there() && slot.join(&c.archive).exists())
        .map(|c| c.path)
        .collect();
    make_bottle(held, engine, zone, thread, &restored)?;
    let done = (|| -> Result<(), String> {
        for checkout in checkouts(zone, thread)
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
        // None for one it hasn't had before.
        for (id, agent) in agents_in(engine, thread)? {
            let archive = slot.join(snapshots::agent_archive(&id));
            if archive.exists() {
                let step = format!("Restoring {}'s conversation", agent.name);
                engine.task().step(&step, || {
                    engine.run_from_file(
                        &thread.bottle,
                        &sh(snapshots::agent_in(&agent.state)),
                        &archive,
                    )
                })?;
            }
        }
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
pub fn losses(engine: &Engine, zone: &Zone, thread: &Thread) -> Result<Vec<String>, String> {
    // Its disks, whatever its bottle's state.
    let mut lost = super::disks::losses(engine.task(), zone, thread)?;
    let notes = super::notes_dir(zone, &thread.name);
    if notes.exists() && !crate::notes::is_empty(&notes) {
        lost.push(format!("its notes, in {}", notes.display()));
    }
    // One that isn't there keeps what was pushed to it: its lane can't be deleted either.
    for one in working(zone, thread).into_iter().filter(Working::is_there) {
        lost.extend(one.lane.unintegrated(&one.repo)?.into_iter().map(|branch| {
            format!(
                "{}: pushed, but not on your branches or origin's",
                one.name(&branch)
            )
        }));
    }
    let state = state_of(engine, zone, thread)?;
    if state == State::Missing {
        return Ok(lost);
    }
    if state == State::Paused {
        lost.extend(unpushed_in_snapshot(zone, thread, &[])?);
        return Ok(lost);
    }
    // Another repo its bottle was made without is still in its snapshot.
    let mounted = bottle_mounts(engine, zone, thread)?;
    if working(zone, thread)
        .iter()
        .any(|one| one.other && !mounted.contains(&one.path))
        && snapshot(zone, thread).is_some()
    {
        lost.extend(unpushed_in_snapshot(zone, thread, &mounted)?);
    }
    // A bottle that can't say what's in it (one broken from inside, say) is no reason to keep it:
    // that it couldn't is what's said to lose.
    let asked = (|| {
        if state != State::Running {
            engine.start(&thread.bottle)?;
        }
        working_in(engine, zone, thread)?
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
    zone: &Zone,
    thread: &Thread,
    but: &[String],
) -> Result<Vec<String>, String> {
    let slot = snapshot(zone, thread).unwrap();
    let mut lost = Vec::new();
    for one in working(zone, thread) {
        // Its own is one which any bottle has, one made before maybe elsewhere.
        if !but.is_empty() && (!one.other || but.contains(&one.path)) {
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
