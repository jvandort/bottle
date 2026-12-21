//! Idle snapshots: bottle serve's own, of a thread whose agent has been at rest a while, so a thread
//! that's never paused (its runner turned off, say) has a recent snapshot to resume from.
//!
//! An agent at rest is one with no activity event (activity.rs) for IDLE. Its thread is then
//! snapshotted (threads::snapshot_idle) and its bottle kept, without asking the agent, unless the
//! bottle is busy with a benchmark in the background, say. One put off is looked at again IDLE
//! later. Once it's been put off for put_off() with no work from the agent, it's taken busy or not. After a snapshot, another needs activity
//! since. That's told from the thread's snapshot_taken and the agent's last event, both on disk, so
//! a restart of bottle serve tells it the same. An agent that never says it's at work (a bottle
//! without the hooks) is never snapshotted this way.
//!
//! A thread is found by its bottle among every repo bottle knows, and the broker's: a bottle that's
//! no thread's (a sidecar) has no snapshot of its own. Which are under way, and put off, is in this
//! process alone; a restart starts afresh.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime};

use super::Bound;
use crate::log::log;
use crate::repos::Repo;
use crate::threads::{self, Thread};

use crate::activity::idle;

/// How often each bottle is looked at: a minute at most.
fn tick() -> Duration {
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

/// Looks at every bottle bound, every tick, for as long as bottle serve runs.
pub fn watch(bound: Arc<dyn Bound + Send + Sync>) {
    let seen: Arc<Mutex<HashMap<String, Seen>>> = Arc::default();
    thread::spawn(move || {
        loop {
            thread::sleep(tick());
            for bottle in bound.all() {
                look(&bottle.name, &seen);
            }
        }
    });
}

/// Someone typing at `bottle`'s Claude (activity::typing), its thread's last snapshot looked up:
/// whether it counted. A bottle that's no thread's has none.
pub fn typing(bottle: &str) -> std::io::Result<bool> {
    let taken = thread_of(bottle)
        .and_then(|(repo, thread)| threads::snapshot_taken(&repo, &thread))
        .map(|t| SystemTime::UNIX_EPOCH + Duration::from_secs_f64(t));
    crate::activity::typing(bottle, taken)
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

fn look(bottle: &str, seen: &Arc<Mutex<HashMap<String, Seen>>>) {
    let Some(last) = crate::activity::last(bottle) else {
        return;
    };
    let now = SystemTime::now();
    {
        let all = seen.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(s) = all.get(bottle)
            && (s.busy || s.not_before.is_some_and(|not_before| now < not_before))
        {
            return;
        }
    }
    if now.duration_since(last).unwrap_or_default() < idle() {
        return;
    }
    let Some((repo, thread)) = thread_of(bottle) else {
        return;
    };
    let taken = threads::snapshot_taken(&repo, &thread)
        .map(|t| SystemTime::UNIX_EPOCH + Duration::from_secs_f64(t));
    if taken.is_some_and(|taken| crate::activity::quiet_since(bottle, taken)) {
        return;
    }
    let check = {
        let mut all = seen.lock().unwrap_or_else(|e| e.into_inner());
        let s = all.entry(bottle.to_string()).or_default();
        s.busy = true;
        // The agent worked since it was first put off, so the while starts afresh.
        if s.put_off_since.is_some_and(|since| last > since) {
            s.put_off_since = None;
        }
        s.put_off_since
            .is_none_or(|since| now.duration_since(since).unwrap_or_default() < put_off())
    };
    let (bottle, seen) = (bottle.to_string(), seen.clone());
    thread::spawn(move || {
        log!("bottle.daemon", "{bottle}: at rest, snapshotting it");
        // An engine of its own: one keeps what it learns in cells, for one thread.
        let engine = crate::engine::Engine::default();
        let taken = threads::snapshot_idle(&engine, &repo, &thread, check);
        let mut all = seen.lock().unwrap_or_else(|e| e.into_inner());
        let s = all.entry(bottle.clone()).or_default();
        s.busy = false;
        let now = SystemTime::now();
        match taken {
            Ok(true) => s.put_off_since = None,
            Ok(false) => {
                s.put_off_since.get_or_insert(now);
                s.not_before = Some(now + idle());
            }
            Err(e) => {
                log!("bottle.daemon", "{bottle}: its snapshot failed: {e}");
                s.not_before = Some(now + idle());
            }
        }
    });
}
