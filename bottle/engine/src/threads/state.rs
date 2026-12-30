//! Where threads are: each one's bottle's state, and its sidecar's.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::UNIX_EPOCH;

use crate::bottles::{Bottle, State, Status};
use crate::engine::Engine;
use crate::snapshots;
use crate::zones::Zone;

use super::{Thread, snapshot};

/// When the thread was last used, its state row (states) saying: its bottle's last use; a paused
/// thread's, when it was paused; else when it was made.
pub fn last_active(zone: &Zone, thread: &Thread, row: &Row) -> f64 {
    last_used(zone, thread, row.status.bottle.as_ref())
}

/// As last_active, `bottle` its bottle's record, if it has one.
pub(super) fn last_used(zone: &Zone, thread: &Thread, bottle: Option<&Bottle>) -> f64 {
    if let Some(when) = bottle.map(|b| b.last_active).filter(|w| *w != 0.0) {
        return when;
    }
    match snapshot(zone, thread) {
        Some(slot) => mtime(&slot.join(snapshots::CLAUDE_ARCHIVE)),
        None => thread.created,
    }
}

/// `threads`, most recently active first.
pub fn recent(
    zone: &Zone,
    mut threads: Vec<Thread>,
    states: &BTreeMap<String, Row>,
) -> Vec<Thread> {
    let when = |t: &Thread| last_active(zone, t, &states[&t.name]);
    threads.sort_by(|a, b| when(b).total_cmp(&when(a)));
    threads
}

/// A thread's state: its bottle's (Paused, for one with a snapshot and no bottle), and its
/// sidecar's, if it has one.
#[derive(Clone, Debug)]
pub struct Row {
    pub status: Status,
    pub sidecar: Option<State>,
    /// Its sidecar's bottle, if it has one made.
    pub sidecar_bottle: Option<crate::bottles::Bottle>,
}

/// Each thread's state, by thread name.
pub fn states(
    engine: &Engine,
    zone: &Zone,
    threads: &[Thread],
) -> Result<BTreeMap<String, Row>, String> {
    let mut names: Vec<String> = threads.iter().map(|t| t.bottle.clone()).collect();
    names.extend(
        threads
            .iter()
            .filter(|t| t.sidecar.is_some())
            .map(Thread::sidecar_bottle),
    );
    let rows = engine.status(&names)?;
    let mut result = BTreeMap::new();
    for t in threads {
        let mut status = rows.get(&t.bottle).cloned().unwrap_or_else(|| Status {
            name: t.bottle.clone(),
            state: State::Missing,
            bottle: None,
        });
        if status.state == State::Missing && snapshot(zone, t).is_some() {
            status.state = State::Paused;
        }
        let of_sidecar = t
            .sidecar
            .is_some()
            .then(|| rows.get(&t.sidecar_bottle()))
            .flatten();
        let sidecar = t
            .sidecar
            .is_some()
            .then(|| of_sidecar.map_or(State::Missing, |r| r.state));
        let sidecar_bottle = of_sidecar.and_then(|r| r.bottle.clone());
        result.insert(
            t.name.clone(),
            Row {
                status,
                sidecar,
                sidecar_bottle,
            },
        );
    }
    Ok(result)
}

pub fn state_of(engine: &Engine, zone: &Zone, thread: &Thread) -> Result<State, String> {
    Ok(
        states(engine, zone, std::slice::from_ref(thread))?[&thread.name]
            .status
            .state,
    )
}

fn mtime(path: &Path) -> f64 {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0.0, |d| d.as_secs_f64())
}
