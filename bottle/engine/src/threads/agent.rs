//! A thread's agent: the one of its features that's an agent, whose feature is how to run it (features'
//! agent), and the one its bottle has.

use crate::bottles::State;
use crate::engine::Engine;
use crate::features::{self, Agent};
use crate::zones::{Settings, Which, Zone, name_of};

use super::Thread;

/// The agent of a thread of the zone with `settings`, by its feature's id. Refused if it has none, or
/// more than one.
pub fn agent_of(zone: &Zone, settings: &Settings) -> Result<(String, Agent), String> {
    features::one_agent(&settings.spec(zone, Which::Own)?.features)?.ok_or_else(|| {
        format!(
            "{} has no agent. Give it one there with `bottle configure --feature AGENT`. The agents are: {}",
            zone.path.display(),
            features::agents().join(", ")
        )
    })
}

/// Whether the thread's bottle has agent `id`, or would, as it has no bottle now and its next is made
/// from its settings.
pub(super) fn has_agent(engine: &Engine, thread: &Thread, id: &str) -> Result<bool, String> {
    let row = &engine.status(std::slice::from_ref(&thread.bottle))?[&thread.bottle];
    Ok(match &row.bottle {
        Some(bottle) if matches!(row.state, State::Running | State::Stopped | State::Created) => {
            bottle.features.iter().any(|f| name_of(f) == id)
        }
        _ => true,
    })
}

/// The agents the thread's bottle has, by feature id, which needn't be the one its next gets.
pub(super) fn agents_in(engine: &Engine, thread: &Thread) -> Result<Vec<(String, Agent)>, String> {
    let row = &engine.status(std::slice::from_ref(&thread.bottle))?[&thread.bottle];
    match &row.bottle {
        Some(bottle) => features::agents_among(&bottle.features),
        None => Ok(Vec::new()),
    }
}
