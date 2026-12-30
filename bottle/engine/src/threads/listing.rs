//! A repo's threads, each with what a listing of them says: how it is, how lately it was used, and what
//! it has where.

use crate::bottles::State;
use crate::engine::Engine;
use crate::timing::span;
use crate::zones::{Which, Zone};

use super::disks::{self, Usage};
use super::{all, goal, last_active, recent, runner_of, snapshot_size, snapshot_taken, states};

/// A thread, as a listing has it.
pub struct Listed {
    pub name: String,
    pub state: State,
    /// When it was last used, in seconds.
    pub active: f64,
    /// Its snapshot, paused or not: a resumed thread keeps the one it came from.
    pub snapshot: Option<Snapshot>,
    /// Every disk it has on runners, its bottle's root too.
    pub disks: Option<Usage>,
    /// Where its bottle is; for one without, where its next is made.
    pub runner: String,
    pub sidecar: Option<Sidecar>,
    /// What it's for, if its agent has said (goal.rs).
    pub goal: Option<String>,
}

pub struct Snapshot {
    /// When it was taken, in seconds.
    pub taken: f64,
    /// In bytes.
    pub size: u64,
}

/// A thread's sidecar, as a listing has it.
pub struct Sidecar {
    /// None if it's on none.
    pub runner: Option<String>,
    /// None if there's none to speak of now (a paused thread's).
    pub state: Option<State>,
    pub disks: Option<Usage>,
}

/// `repo`'s threads, most recently active first.
pub fn listed(engine: &Engine, zone: &Zone) -> Result<Vec<Listed>, String> {
    let threads = span("threads", || all(zone))?;
    let states = span("states", || states(engine, zone, &threads))?;
    let threads = span("most recent first", || recent(zone, threads, &states));
    // Each one's disks, and its sidecar's, and how much of each is used, asked of each runner
    // they're on once.
    let held = threads
        .iter()
        .map(|t| {
            let (disks, row) = (disks::load(zone, t)?, &states[&t.name]);
            Ok((
                disks::held(&disks, false, row.status.bottle.as_ref()),
                disks::held(&disks, true, row.sidecar_bottle.as_ref()),
            ))
        })
        .collect::<Result<Vec<_>, String>>()?;
    let on = held
        .iter()
        .flat_map(|(own, sidecar)| own.iter().chain(sidecar))
        .map(|d| d.runner.clone())
        .collect();
    let there = span("disks", || disks::used_on(engine.task(), &on));
    let each = threads.iter().zip(&held).map(|(thread, (own, sidecars))| {
        let row = &states[&thread.name];
        let bottle = row.status.bottle.as_ref();
        let runner = match bottle.map(|b| &b.runner).filter(|r| !r.is_empty()) {
            Some(runner) => runner.clone(),
            None => runner_of(zone, thread)?.unwrap_or_else(|| crate::runners::LOCAL.into()),
        };
        let sidecar = match &thread.sidecar {
            None => None,
            Some(settings) => Some(Sidecar {
                runner: settings.runner(zone, Which::Sidecar)?,
                state: row.sidecar.filter(|s| *s != State::Missing),
                disks: disks::usage(sidecars, &there),
            }),
        };
        Ok(Listed {
            name: thread.name.clone(),
            state: row.status.state,
            active: last_active(zone, thread, row),
            snapshot: snapshot_size(zone, thread)
                .zip(snapshot_taken(zone, thread))
                .map(|(size, taken)| Snapshot { taken, size }),
            disks: disks::usage(own, &there),
            runner,
            sidecar,
            goal: goal(zone, thread)?,
        })
    });
    each.collect()
}
