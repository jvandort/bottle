//! Idle snapshots: when a thread whose agent has been at rest a while is due one, so a thread that's
//! never paused (its runner turned off, say) has a recent snapshot to resume from. bottle serve asks,
//! of each bottle it answers, every tick.
//!
//! An agent at rest is one with no activity event (activity.rs) for IDLE. Its thread is then
//! snapshotted (threads::snapshot_idle) and its bottle kept, without asking the agent, unless the
//! bottle is busy with a benchmark in the background, say. One put off is looked at again IDLE
//! later. Once it's been put off for put_off() with no work from the agent, it's taken busy or not.
//! After a snapshot, another needs activity since. That's told from the thread's snapshot_taken and the agent's last event, both on disk, so
//! a restart of bottle serve tells it the same. An agent that never says it's at work (a bottle
//! without the hooks) is never snapshotted this way.
//!
//! A thread is found by its bottle among every repo bottle knows, and the broker's: a bottle that's
//! no thread's (a sidecar) has no snapshot of its own. Which are under way, and put off, is in this
//! process alone; a restart starts afresh.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use crate::activity::idle;
use crate::log::log;
use crate::repos::Repo;
use crate::task::Task;
use crate::threads::{self, Thread};

/// How often each bottle is looked at: a minute at most.
pub fn tick() -> Duration {
    (idle() / 4).min(Duration::from_secs(60))
}

/// What's kept of a bottle between looks.
#[derive(Default)]
struct Seen {
    /// A snapshot under way.
    busy: bool,
    /// Not looked at again before this, because the last was put off or failed.
    not_before: Option<SystemTime>,
    /// When the snapshot was first put off for the bottle being busy, since the last one taken and
    /// the agent's last work.
    put_off_since: Option<SystemTime>,
}

/// The longest a busy bottle puts its snapshot off, 8 IDLEs or 2 hours.
fn put_off() -> Duration {
    idle() * 8
}

/// Someone typing at `bottle`'s Claude (activity::typing), its thread's last snapshot looked up:
/// whether it counted. A bottle that's no thread's has none.
pub fn typing(bottle: &str) -> std::io::Result<bool> {
    let taken = thread_of(bottle).and_then(|(repo, thread)| taken(&repo, &thread));
    crate::activity::typing(bottle, taken)
}

/// When the thread's last snapshot was taken.
fn taken(repo: &Repo, thread: &Thread) -> Option<SystemTime> {
    threads::snapshot_taken(repo, thread)
        .map(|t| SystemTime::UNIX_EPOCH + Duration::from_secs_f64(t))
}

/// The thread whose bottle is `bottle`, and its repo.
fn thread_of(bottle: &str) -> Option<(Repo, Thread)> {
    crate::repos::known()
        .into_iter()
        .chain([crate::broker::repo()])
        .find_map(|repo| {
            let thread = threads::all(&repo)
                .ok()?
                .into_iter()
                .find(|t| t.bottle == bottle)?;
            Some((repo, thread))
        })
}

/// A thread to snapshot, its agent at rest.
pub struct Due {
    repo: Repo,
    thread: Thread,
    /// Whether it's put off if its bottle is busy.
    check: bool,
}

/// What's known of each bottle, as snapshots are taken and put off.
#[derive(Default)]
pub struct Idle {
    seen: Mutex<HashMap<String, Seen>>,
}

impl Idle {
    /// Looks at `bottle`: its thread, if it's due a snapshot, which `snapshot` must then take, as none
    /// is due while one is under way.
    pub fn due(&self, bottle: &str) -> Option<Due> {
        let last = crate::activity::last(bottle)?;
        let now = SystemTime::now();
        if self.seen().get(bottle).is_some_and(|s| s.waits(now))
            || now.duration_since(last).unwrap_or_default() < idle()
        {
            return None;
        }
        let (repo, thread) = thread_of(bottle)?;
        if taken(&repo, &thread).is_some_and(|taken| crate::activity::quiet_since(bottle, taken)) {
            return None;
        }
        let check = self
            .seen()
            .entry(bottle.to_string())
            .or_default()
            .start(last, now);
        Some(Due {
            repo,
            thread,
            check,
        })
    }

    /// Takes the snapshot that's due, for `task`, or puts it off.
    pub fn snapshot(&self, task: &Task, due: &Due) {
        let bottle = &due.thread.bottle;
        log!("bottle.daemon", "{bottle}: at rest, snapshotting it");
        // An engine of its own: one keeps what it learns in cells, for one thread.
        let engine = crate::engine::Engine::new(task.clone());
        let taken = threads::snapshot_idle(&engine, &due.repo, &due.thread, due.check);
        if let Err(e) = &taken {
            log!("bottle.daemon", "{bottle}: its snapshot failed: {e}");
        }
        self.seen()
            .entry(bottle.clone())
            .or_default()
            .end(&taken, SystemTime::now());
    }

    fn seen(&self) -> MutexGuard<'_, HashMap<String, Seen>> {
        self.seen.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Seen {
    /// Whether it isn't to be looked at yet.
    fn waits(&self, now: SystemTime) -> bool {
        self.busy || self.not_before.is_some_and(|not_before| now < not_before)
    }

    /// Its snapshot starts, its agent's last work being at `last`: whether a busy bottle still puts
    /// it off.
    fn start(&mut self, last: SystemTime, now: SystemTime) -> bool {
        self.busy = true;
        // The agent worked since it was first put off, so the while starts afresh.
        if self.put_off_since.is_some_and(|since| last > since) {
            self.put_off_since = None;
        }
        self.put_off_since
            .is_none_or(|since| now.duration_since(since).unwrap_or_default() < put_off())
    }

    /// Its snapshot ended: taken, put off, or failed.
    fn end(&mut self, taken: &Result<bool, String>, now: SystemTime) {
        self.busy = false;
        match taken {
            Ok(true) => self.put_off_since = None,
            Ok(false) => {
                self.put_off_since.get_or_insert(now);
                self.not_before = Some(now + idle());
            }
            Err(_) => self.not_before = Some(now + idle()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_busy_bottle_puts_its_snapshot_off_only_so_long_and_afresh_once_its_agent_works() {
        let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let (work, mut seen) = (start - idle(), Seen::default());
        assert!(seen.start(work, start));
        // Under way, and then put off for a while.
        assert!(seen.waits(start));
        seen.end(&Ok(false), start);
        assert!(seen.waits(start));
        assert!(!seen.waits(start + idle()));
        assert!(seen.start(work, start + idle()));
        seen.end(&Ok(false), start + idle());
        // Busy or not, once it's been long enough since it was first put off.
        let late = start + put_off();
        assert!(!seen.start(work, late));
        seen.end(&Err("no room".into()), late);
        assert!(seen.waits(late));
        assert!(!seen.start(work, late + idle()));
        // But the agent's worked since.
        assert!(seen.start(late, late + idle()));
        seen.end(&Ok(true), late + idle());
        assert!(seen.put_off_since.is_none());
    }
}
