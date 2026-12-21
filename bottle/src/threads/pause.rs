//! Pausing a thread (its work and Claude's kept in a snapshot, its bottle deleted) and resuming it.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use crate::bottles::State;
use crate::engine::Engine;
use crate::lanes::Lane;
use crate::repos::Repo;
use crate::serve::messages;
use crate::snapshots;
use crate::store::{self, Content};

use super::checkouts::{archive_at, checkouts, lanes, paths, register_lanes};
use super::lifecycle::{bottle_mounts, make_bottle, workdir};
use super::sessions::{sh, stop_sessions};
use super::sidecar::delete_sidecar;
use super::state::state_of;
use super::{Thread, directory, save, snapshot};

/// Lists a workspace's own branches and whether it has uncommitted changes, one per line,
/// tab-separated so a name is never split.
pub fn work_script(workspace: &str) -> String {
    let workspace = crate::shell::quote(workspace);
    format!(
        "cd {workspace} 2>/dev/null && git rev-parse --git-dir >/dev/null 2>&1 || exit 0
git for-each-ref --format='%(refname:short)%09%(objectname)' refs/heads
git symbolic-ref -q HEAD >/dev/null || printf '(detached HEAD)\\t%s\\n' \"$(git rev-parse HEAD)\"
[ -z \"$(git status --porcelain)\" ] || printf '(uncommitted changes)\\n'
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
        engine.start(&thread.bottle)?;
    }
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
    stop_sessions(engine, thread)?;
    take(engine, repo, thread, Take::Whole)?;
    // Snapshotted: the pause is made, and what's left of it is done, interrupted or not.
    crate::interrupt::shielded(|| -> Result<(), String> {
        engine.delete(&thread.bottle)?;
        delete_sidecar(engine, thread)?;
        Ok(())
    })?;
    crate::log::log!("threads", "{}: paused", thread.name);
    Ok(())
}

/// Snapshot the running thread and keep its bottle, as bottle serve does when the agent's been quiet
/// a while (serve/idle.rs). Returns whether it was taken. The agent isn't asked, since the bottle
/// is kept and what only its context holds isn't lost. With `check`, it's put off while the bottle
/// is busy (busy.rs), so it doesn't disturb a benchmark, say. Its archives are made at the lowest
/// CPU and I/O priority, and leave out untracked files over MAX_UNTRACKED (Take::Light). Claude
/// goes on running. Its archive is taken last, so whatever it writes as it finishes a turn has the
/// most time to be written, and it's tried again if tar saw it change (archive_claude).
pub fn snapshot_idle(
    engine: &Engine,
    repo: &Repo,
    thread: &Thread,
    check: bool,
) -> Result<bool, String> {
    if check && is_busy(engine, thread)? {
        crate::log::log!("threads", "{}: busy, its snapshot put off", thread.name);
        return Ok(false);
    }
    take(engine, repo, thread, Take::Light)?;
    crate::log::log!("threads", "{}: snapshotted, idle", thread.name);
    Ok(true)
}

/// Whether the thread's bottle is busy (busy.rs), its /proc/stat read through exec.
fn is_busy(engine: &Engine, thread: &Thread) -> Result<bool, String> {
    let read = || -> Result<String, String> {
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
fn take(engine: &Engine, repo: &Repo, thread: &Thread, how: Take) -> Result<(), String> {
    let staging = store::staging(&directory(repo, &thread.name))?;
    let saved = (|| -> Result<(), String> {
        // Each checkout's archive the snapshot before had: replaced, or else gone, so none is left
        // from an older snapshot.
        let older: Vec<String> = store::current_slot(&directory(repo, &thread.name))
            .and_then(|slot| fs::read_dir(slot).ok())
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| snapshots::is_checkout_archive(name))
            .collect();
        let mut taken: Vec<(String, PathBuf)> = Vec::new();
        let ours = checkouts(repo, thread);
        for path in bottle_mounts(engine, repo, thread)? {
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
        let mut archived: Vec<(&str, Content)> = older
            .iter()
            .filter(|name| !taken.iter().any(|(t, _)| t == *name))
            .map(|name| (name.as_str(), Content::Leave))
            .collect();
        archived.extend(
            taken
                .iter()
                .map(|(name, archive)| (name.as_str(), Content::Move(archive.clone()))),
        );
        let claude = staging.join(snapshots::CLAUDE_ARCHIVE);
        let work = staging.join(snapshots::WORK);
        engine.run_to_file(
            &thread.bottle,
            &how.sh(work_script(&workdir(engine, repo, thread)?)),
            &work,
        )?;
        archive_claude(engine, thread, &claude, how)?;
        snapshots::check(&claude)?;
        archived.push((snapshots::CLAUDE_ARCHIVE, Content::Move(claude)));
        archived.push((snapshots::WORK, Content::Move(work)));
        save(repo, thread, archived)
    })();
    let _ = fs::remove_dir_all(&staging);
    saved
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
    let kept: Vec<String> = paths(&checkouts(repo, thread))
        .iter()
        .map(|p| format!("`{p}`"))
        .collect();
    let last = match super::snapshot_size(repo, thread) {
        Some(size) => format!(
            "The last snapshot of this thread took {}.",
            crate::cli::output::human_size(size)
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
    let from = messages::address(messages::SNAPSHOT, &thread.bottle)
        .map_err(|e| format!("couldn't ask: {e}"))?;
    let sent = engine.run(
        &thread.bottle,
        &[
            messages::BOTTLE_EVENT.to_string(),
            "send".into(),
            "-t".into(),
            "10".into(),
            "-f".into(),
            from,
        ],
        Some(&interrupt_text(repo, thread)),
        false,
    )?;
    if sent.code != 0 {
        let because = if sent.code == 75 {
            "no Claude session took the message".to_string()
        } else {
            format!("its channel didn't take the message: exit {}", sent.code)
        };
        crate::log::say!(
            "threads",
            "bottle: {}'s agent wasn't asked to get ready ({because}): snapshotting it as it is",
            thread.name
        );
        return Ok(());
    }
    crate::log::say!(
        "threads",
        "Asked {}'s agent to get ready for the snapshot; waiting for it to reply (Ctrl-C stops \
         the pause; `bottle pause --force` doesn't ask)...",
        thread.name
    );
    loop {
        crate::interrupt::check()?;
        let Some(answer) = listening.next(Duration::from_millis(200))? else {
            continue;
        };
        let ready = answer
            .trim()
            .trim_matches('`')
            .eq_ignore_ascii_case("snapshot");
        if ready {
            crate::log::say!("threads", "{}'s agent is ready.", thread.name);
            return Ok(());
        }
        crate::log::say!(
            "threads",
            "{}'s agent says: {}\n(still waiting for `snapshot`)",
            thread.name,
            answer.trim()
        );
    }
}

/// A new bottle for a paused thread, with its snapshot restored; on any failure, still paused.
pub(super) fn resume(engine: &Engine, repo: &Repo, thread: &Thread) -> Result<(), String> {
    let slot = snapshot(repo, thread).unwrap();
    if !thread.broker {
        register_lanes(repo, thread)?; // repairs them, if they were edited meanwhile
    }
    make_bottle(engine, repo, thread)?;
    let restored = (|| -> Result<(), String> {
        for checkout in checkouts(repo, thread) {
            let (path, archive) = (&checkout.path, slot.join(&checkout.archive));
            // A snapshot of a bottle that hadn't the mount (one from before notes) has nothing of
            // it to restore: it's checked out afresh.
            if archive.exists() {
                engine.run_from_file(
                    &thread.bottle,
                    &sh(snapshots::workspace_in(path)),
                    &archive,
                )?;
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
            engine.run(&thread.bottle, &sh(script), None, true)?;
            // Then what the archive left to the index, from those objects.
            engine.run(
                &thread.bottle,
                &sh(snapshots::rebuild(&mount.path)),
                None,
                true,
            )?;
        }
        engine.run_from_file(
            &thread.bottle,
            &sh(snapshots::CLAUDE_IN),
            &slot.join(snapshots::CLAUDE_ARCHIVE),
        )?;
        Ok(())
    })();
    if let Err(e) = restored {
        crate::interrupt::shielded(|| {
            let _ = engine.delete(&thread.bottle);
            let _ = delete_sidecar(engine, thread);
        });
        return Err(e);
    }
    crate::log::log!("threads", "{}: resumed", thread.name);
    Ok(())
}

/// What deleting the thread would lose, for the user to read first.
///
/// Branches in the lane that aren't on the user's branches or origin's, and work that never reached
/// the lane: read from the bottle, which is started if it's stopped, or from a paused thread's
/// snapshot.
pub fn losses(engine: &Engine, repo: &Repo, thread: &Thread) -> Result<Vec<String>, String> {
    if thread.broker {
        return Ok(Vec::new()); // no lane in a repo of yours, and its notes stay where they are
    }
    let mut lost = Vec::new();
    for (path, lane) in lanes(repo, thread) {
        lost.extend(
            lane.unintegrated(&path)?
                .into_iter()
                .map(|branch| format!("{branch}: pushed, but not on your branches or origin's")),
        );
    }
    let state = state_of(engine, repo, thread)?;
    if state == State::Missing {
        return Ok(lost);
    }
    let work = if state == State::Paused {
        // As the bottle saw it at pause: the snapshot itself is never opened here (see
        // snapshots.rs).
        let path = snapshot(repo, thread).unwrap().join(snapshots::WORK);
        fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?
    } else {
        // A bottle that can't say what's in it (one broken from inside, say) is no reason to keep it:
        // that it couldn't is what's said to lose.
        let asked = if state == State::Running {
            Ok(())
        } else {
            engine.start(&thread.bottle)
        }
        .and_then(|()| {
            engine.run(
                &thread.bottle,
                &sh(work_script(&workdir(engine, repo, thread)?)),
                None,
                true,
            )
        });
        match asked {
            Ok(out) => out.stdout,
            Err(e) => {
                crate::interrupt::check()?;
                lost.push(format!(
                    "whatever is in the bottle, which couldn't be asked what it has ({e})"
                ));
                return Ok(lost);
            }
        }
    };
    let place = if state == State::Paused {
        "the snapshot"
    } else {
        "the bottle"
    };
    lost.extend(unpushed(repo, &thread.name, &work, place)?);
    Ok(lost)
}

/// What `work` (work_script's, of a bottle of thread `name`'s) has that the lane doesn't: its
/// branches never pushed, and its uncommitted changes, said to be in `place`.
pub(super) fn unpushed(
    repo: &Repo,
    name: &str,
    work: &str,
    place: &str,
) -> Result<Vec<String>, String> {
    let (mut tips, mut dirty) = (BTreeMap::new(), false);
    for line in work.lines() {
        let (branch, commit) = line.split_once('\t').unwrap_or((line, ""));
        if branch == "(uncommitted changes)" {
            dirty = true;
        } else if !commit.is_empty() {
            tips.insert(branch.to_string(), commit.to_string());
        }
    }
    let mut lost: Vec<String> = Lane::of(name)
        .unsaved(&repo.path, &tips)?
        .into_iter()
        .map(|branch| format!("{branch}: in {place}, never pushed"))
        .collect();
    if dirty {
        lost.push(format!("uncommitted changes in {place}"));
    }
    Ok(lost)
}
