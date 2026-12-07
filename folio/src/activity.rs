//! A bottle's agent at work: when it last said so, as an event of its own (Claude Code's hooks run
//! `bottle-event activity` on every prompt, tool use and stop, which POSTs to folio serve's
//! `http://bottle.internal/activity`). The events aren't read for what they say, which the agent
//! could make anything: any is the agent at work, and a while without one is the agent at rest.
//!
//! Someone typing a prompt, which can take longer to write than IDLE, is told apart: its channel,
//! `bottle-event serve`, POSTs `/typing` each minute Claude's terminal was read from. A window's
//! focus or a mouse reads from it too, so typing counts as work only while a snapshot is due
//! (`typing`): it puts one off, and never makes one due.
//!
//! The last one is a file's time, `activity/<bottle>` in folio's home: folio serve's to write, anyone's
//! to read, kept across folio serve's restarts. A bottle's name is its thread's, so a thread made,
//! deleted or renamed takes its file with it (forget, rename): a new thread of an old one's name
//! would otherwise start out with that one's last event, at rest from the first, and be asked for a
//! snapshot before its agent had done anything.

use std::fs;
use std::io;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

fn path(bottle: &str) -> PathBuf {
    crate::home().join("activity").join(bottle)
}

/// When `bottle`'s agent last said it was at work; None if it never has.
pub fn last(bottle: &str) -> Option<SystemTime> {
    fs::metadata(path(bottle)).and_then(|m| m.modified()).ok()
}

/// How long an agent without an event is at rest, how long it has to answer, and how long what
/// follows a snapshot is still its: 15 minutes, longer than a foreground command runs (10), or
/// $FOLIO_IDLE_SECONDS (tests).
pub fn idle() -> Duration {
    Duration::from_secs(
        std::env::var("FOLIO_IDLE_SECONDS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(15 * 60),
    )
}

/// Whether `bottle`'s agent is at rest, and has done nothing since a snapshot `taken` then but in
/// the IDLE after it (the rest of the turn that answered its ask, as serve/idle.rs has it); not if
/// it never said it was at work, there being no telling.
pub fn quiet_since(bottle: &str, taken: SystemTime) -> bool {
    last(bottle).is_some_and(|last| {
        SystemTime::now().duration_since(last).unwrap_or_default() >= idle()
            && last <= taken + idle()
    })
}

/// Whether `bottle`'s agent has done what a snapshot would want since its last one, `taken` (None
/// if it has none): work after the IDLE that follows it, the rest of the turn that answered its
/// ask being the snapshot's. Not if it never said it was at work.
pub fn due(bottle: &str, taken: Option<SystemTime>) -> bool {
    last(bottle).is_some_and(|last| taken.is_none_or(|taken| last > taken + idle()))
}

/// Someone typing at `bottle`'s Claude, now, which puts a snapshot that's due off: as work, if one
/// is (`due`), and nothing if none is, since typing never sent changes nothing a snapshot keeps.
/// Typing is told by the terminal being read at all, which a window's focus or a mouse does too,
/// and that alone mustn't make a snapshot due. Whether it counted.
pub fn typing(bottle: &str, taken: Option<SystemTime>) -> io::Result<bool> {
    if !due(bottle, taken) {
        return Ok(false);
    }
    record(bottle)?;
    Ok(true)
}

/// `bottle`'s agent is at work, now.
pub fn record(bottle: &str) -> io::Result<()> {
    let path = path(bottle);
    fs::create_dir_all(path.parent().unwrap())?;
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)?;
    file.set_modified(SystemTime::now())
}

/// `bottle` has no agent's events yet: a new thread's, or none.
pub fn forget(bottle: &str) -> io::Result<()> {
    match fs::remove_file(path(bottle)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// `from`'s events are `to`'s: its thread was renamed. `to`'s own, an older thread's, go.
pub fn rename(from: &str, to: &str) -> io::Result<()> {
    forget(to)?;
    match fs::rename(path(from), path(to)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_event_is_when_it_came() {
        let _home = crate::tempdir::isolated();
        assert_eq!(last("b"), None);
        let before = SystemTime::now();
        record("b").unwrap();
        let first = last("b").unwrap();
        assert!(first >= before);
        std::thread::sleep(std::time::Duration::from_millis(20));
        record("b").unwrap();
        assert!(last("b").unwrap() > first);
        assert_eq!(last("other"), None);
    }

    #[test]
    fn typing_counts_only_while_a_snapshot_is_due() {
        let home = crate::tempdir::isolated();
        crate::tempdir::set(&home, "FOLIO_IDLE_SECONDS", "1");
        // Never at work: nothing's due, and typing doesn't make it so.
        assert!(!typing("b", None).unwrap());
        assert_eq!(last("b"), None);
        // At work, never snapshotted: due, so typing counts.
        record("b").unwrap();
        assert!(typing("b", None).unwrap());
        // Snapshotted since, and only the answer's turn after: typing changes nothing.
        let taken = SystemTime::now();
        record("b").unwrap();
        let before = last("b").unwrap();
        std::thread::sleep(Duration::from_millis(1100));
        assert!(!typing("b", Some(taken)).unwrap());
        assert_eq!(last("b"), Some(before));
        // Work after that: due, and typing puts it off.
        record("b").unwrap();
        assert!(due("b", Some(taken)));
        assert!(typing("b", Some(taken)).unwrap());
    }

    #[test]
    fn forgotten_and_renamed_events_go_with_their_thread() {
        let _home = crate::tempdir::isolated();
        forget("b").unwrap();
        record("b").unwrap();
        forget("b").unwrap();
        assert_eq!(last("b"), None);
        record("old").unwrap();
        let when = last("old").unwrap();
        record("new").unwrap();
        rename("old", "new").unwrap();
        assert_eq!(last("old"), None);
        assert_eq!(last("new"), Some(when));
        rename("old", "new").unwrap();
        assert_eq!(last("new"), None);
    }
}
