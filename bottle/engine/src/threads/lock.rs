//! A thread's lock: held by whatever changes its bottle, its snapshot, or its record, so that one of
//! them is done at a time. bottle serve takes idle snapshots unasked, and one taken while the thread
//! was being stopped would start its bottle again, and could put back a record changed meanwhile.
//!
//! It's an advisory lock on a file in the thread's directory, which the system lets go of however its
//! holder ends. The file says what the holder is doing, for whoever waits. The thread is read again
//! once it's held, as it may have changed since the command read it. A lock isn't taken twice: what's
//! called while it's held doesn't take it.

use crate::lock::Lock;
use crate::repos::Repo;
use crate::task::Task;

pub(super) use super::record::Held;
use super::{Thread, directory, recorded};

pub(super) const FILE: &str = "lock";

fn lock(repo: &Repo, thread: &Thread) -> Lock {
    Lock::at(directory(repo, &thread.name).join(FILE))
}

/// The thread's lock, waited for, and the thread as it is now. `doing` is what's being done to it, as
/// "stopped". Whoever waits is told what for, and Ctrl-C ends the wait.
pub(super) fn take(
    task: &Task,
    repo: &Repo,
    thread: &Thread,
    doing: &str,
) -> Result<(Held, Thread), String> {
    present(repo, thread)?;
    let held = lock(repo, thread).take(task, doing, |holder| {
        crate::task::say!(
            task,
            "threads",
            "Thread {} is being {}: waiting for that to finish (Ctrl-C to give up)...",
            thread.name,
            match holder {
                "" => "changed",
                doing => doing,
            }
        );
    });
    let held = held.or_else(|e| present(repo, thread).and(Err(e)))?;
    let held = Held::new(held, thread.name.clone());
    Ok((held, now(repo, thread)?))
}

/// The lock of a thread that's not there yet, `name`, for whoever makes it: held from asking
/// whether the name's free until its record's written, so two makers of one name don't both find it
/// free. Whoever waits is told why, and Ctrl-C ends the wait.
pub(super) fn claim(task: &Task, repo: &Repo, name: &str) -> Result<Held, String> {
    let dir = directory(repo, name);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let held = Lock::at(dir.join(FILE)).take(task, "made", |_| {
        crate::task::say!(
            task,
            "threads",
            "Thread {name} is being made: waiting for that to finish (Ctrl-C to give up)..."
        );
    })?;
    Ok(Held::new(held, name.into()))
}

/// As claim, but None if it's held: the thread's being made, or changed.
pub(super) fn try_claim(repo: &Repo, name: &str) -> Result<Option<Held>, String> {
    let dir = directory(repo, name);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let held = Lock::at(dir.join(FILE)).try_take("having its left notes deleted")?;
    Ok(held.map(|held| Held::new(held, name.into())))
}

/// As take, but None if something else holds it.
pub(super) fn try_take(
    repo: &Repo,
    thread: &Thread,
    doing: &str,
) -> Result<Option<(Held, Thread)>, String> {
    present(repo, thread)?;
    let taken = lock(repo, thread).try_take(doing);
    let Some(held) = taken.or_else(|e| present(repo, thread).and(Err(e)))? else {
        return Ok(None);
    };
    let held = Held::new(held, thread.name.clone());
    Ok(Some((held, now(repo, thread)?)))
}

/// Refused if the thread's gone: its lock went with it.
fn present(repo: &Repo, thread: &Thread) -> Result<(), String> {
    recorded(repo, &thread.name)
        .map(|_| ())
        .ok_or_else(|| format!("there's no thread {} any more", thread.name))
}

/// The thread as it's recorded, read with its lock held: deleted or renamed meanwhile, there's
/// none. Archived meanwhile, only what was for an archived one goes on.
fn now(repo: &Repo, thread: &Thread) -> Result<Thread, String> {
    let now = recorded(repo, &thread.name)
        .ok_or_else(|| format!("there's no thread {} any more", thread.name))?;
    if now.archived.is_some() && thread.archived.is_none() {
        return Err(format!(
            "thread {name} is archived; `bottle unarchive {name}` brings it back",
            name = thread.name
        ));
    }
    Ok(now)
}
