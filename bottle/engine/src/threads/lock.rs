//! A thread's lock: held by whatever changes its bottle, its snapshot, or its record, so that one of
//! them is done at a time. bottle serve takes idle snapshots unasked, and one taken while the thread
//! was being stopped would start its bottle again, and could put back a record changed meanwhile.
//!
//! It's an advisory lock on a file in the thread's directory, which the system lets go of however its
//! holder ends. The file says what the holder is doing, for whoever waits. The thread is read again
//! once it's held, as it may have changed since the command read it. A lock isn't taken twice: what's
//! called while it's held doesn't take it.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read, Seek, Write};
use std::time::Duration;

use crate::repos::Repo;
use crate::task::Task;

use super::{Thread, directory, recorded};

const FILE: &str = "lock";

/// The lock, held until this is dropped.
#[derive(Debug)]
pub(super) struct Held {
    _file: File,
}

/// The thread's lock, waited for, and the thread as it is now. `doing` is what's being done to it, as
/// "stopped". Whoever waits is told what for, and Ctrl-C ends the wait.
pub(super) fn take(
    task: &Task,
    repo: &Repo,
    thread: &Thread,
    doing: &str,
) -> Result<(Held, Thread), String> {
    let mut said = false;
    loop {
        if let Some(held) = try_take(repo, thread, doing)? {
            return Ok(held);
        }
        if !said {
            said = true;
            crate::task::say!(
                task,
                "threads",
                "Thread {} is being {}: waiting for that to finish (Ctrl-C to give up)...",
                thread.name,
                holder(repo, thread)
            );
        }
        std::thread::sleep(Duration::from_millis(100));
        task.check()?;
    }
}

/// As take, but None if something else holds it.
pub(super) fn try_take(
    repo: &Repo,
    thread: &Thread,
    doing: &str,
) -> Result<Option<(Held, Thread)>, String> {
    let path = directory(repo, &thread.name).join(FILE);
    let failed = |e: std::io::Error| format!("{}: {e}", path.display());
    let gone = || format!("there's no thread {} any more", thread.name);
    recorded(repo, &thread.name).ok_or_else(gone)?;
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&path)
        .map_err(failed)?;
    match file.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Ok(None),
        Err(TryLockError::Error(e)) => return Err(failed(e)),
    }
    file.set_len(0)
        .and_then(|()| file.rewind())
        .and_then(|()| file.write_all(doing.as_bytes()))
        .map_err(failed)?;
    // Read with it held: deleted or renamed meanwhile, there's none.
    let now = recorded(repo, &thread.name).ok_or_else(gone)?;
    // Archived meanwhile, only what was for an archived one goes on.
    if now.archived.is_some() && thread.archived.is_none() {
        return Err(format!(
            "thread {name} is archived; `bottle unarchive {name}` brings it back",
            name = thread.name
        ));
    }
    Ok(Some((Held { _file: file }, now)))
}

/// What's being done to the thread, as whoever holds its lock says.
fn holder(repo: &Repo, thread: &Thread) -> String {
    let mut doing = String::new();
    let _ = File::open(directory(repo, &thread.name).join(FILE))
        .and_then(|mut f| f.read_to_string(&mut doing));
    match doing.as_str() {
        "" => "changed".into(),
        _ => doing,
    }
}
