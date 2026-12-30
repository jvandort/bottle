//! A thread's lock: held by whatever changes its bottle, its snapshot, or its record, so that one of
//! them is done at a time. bottle serve takes idle snapshots unasked, and one taken while the thread
//! was being stopped would start its bottle again, and could put back a record changed meanwhile.
//!
//! It's an advisory lock on a file in the thread's directory, which the system lets go of however its
//! holder ends. The file says what the holder is doing, for whoever waits. The thread is read again
//! once it's held, as it may have changed since the command read it. A lock isn't taken twice: what's
//! called while it's held doesn't take it.

use crate::lock::Lock;
use crate::task::Task;
use crate::zones::Zone;

pub(super) use super::record::Held;
use super::{Thread, directory, recorded};

pub(super) const FILE: &str = "lock";

fn lock(zone: &Zone, thread: &Thread) -> Lock {
    Lock::at(directory(zone, &thread.name).join(FILE))
}

/// The thread's lock, waited for, and the thread as it is now. `doing` is what's being done to it, as
/// "stopped". Whoever waits is told what for, and Ctrl-C ends the wait.
pub(super) fn take(
    task: &Task,
    zone: &Zone,
    thread: &Thread,
    doing: &str,
) -> Result<(Held, Thread), String> {
    present(zone, thread)?;
    let held = lock(zone, thread).take(task, doing, |holder| {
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
    let held = held.or_else(|e| present(zone, thread).and(Err(e)))?;
    let held = Held::new(held, thread.name.clone());
    Ok((held, now(zone, thread)?))
}

/// The lock of a thread that's not there yet, `name`, for whoever makes it: held from asking
/// whether the name's free until its record's written, so two makers of one name don't both find it
/// free. Whoever waits is told why, and Ctrl-C ends the wait.
pub(super) fn claim(task: &Task, zone: &Zone, name: &str) -> Result<Held, String> {
    let dir = directory(zone, name);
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

/// As take, but None if something else holds it.
pub(super) fn try_take(
    zone: &Zone,
    thread: &Thread,
    doing: &str,
) -> Result<Option<(Held, Thread)>, String> {
    present(zone, thread)?;
    let taken = lock(zone, thread).try_take(doing);
    let Some(held) = taken.or_else(|e| present(zone, thread).and(Err(e)))? else {
        return Ok(None);
    };
    let held = Held::new(held, thread.name.clone());
    Ok(Some((held, now(zone, thread)?)))
}

/// Refused if the thread's gone: its lock went with it.
fn present(zone: &Zone, thread: &Thread) -> Result<(), String> {
    recorded(zone, &thread.name)
        .map(|_| ())
        .ok_or_else(|| format!("there's no thread {} any more", thread.name))
}

/// The thread as it's recorded, read with its lock held: deleted or renamed meanwhile, there's
/// none. Archived meanwhile, only what was for an archived one goes on.
fn now(zone: &Zone, thread: &Thread) -> Result<Thread, String> {
    let now = recorded(zone, &thread.name)
        .ok_or_else(|| format!("there's no thread {} any more", thread.name))?;
    if now.archived.is_some() && thread.archived.is_none() {
        return Err(format!(
            "thread {name} is archived; `bottle unarchive {name}` brings it back",
            name = thread.name
        ));
    }
    Ok(now)
}
