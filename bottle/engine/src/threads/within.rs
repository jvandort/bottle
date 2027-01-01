//! The threads within a zone, as the agent of one that may message them is told of them.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use time::OffsetDateTime;

use crate::activity;
use crate::bottles::{self, Bottle};
use crate::zones::{self, Which, Zone};

use super::{Thread, all, claims, goal, of_bottle};

/// A zone, its threads, most recently active first, those with no record of it last, and the zones in it,
/// each in the nearest one around it.
#[derive(Debug, Serialize)]
pub struct Within {
    /// What it's called (Zone::called).
    pub zone: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub threads: Vec<Told>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub zones: Vec<Within>,
}

/// A thread, as another's agent is told of it.
#[derive(Debug, Serialize)]
pub struct Told {
    pub thread: String,
    /// Whether it's the one that asks.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub you: bool,
    /// What it's for, if its agent has said (goal.rs).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    /// When its agent last worked (activity::last), to the minute, in UTC, whether or not it's running;
    /// None if there's no record of it, as for a thread that hasn't worked since bottle's kept one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active: Option<String>,
    /// Its bottle's name, which a message goes to, if that's running.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bottle: Option<String>,
    /// That it's running, but no message can be sent to its agent, or it has none.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub takes_no_messages: bool,
    /// The links it claims to work on (claims.rs).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub claims: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub permissions: Vec<String>,
}

/// The zone at `top` and those beneath it, as the thread whose bottle is `you` is told of them. Which
/// bottles are running, `running` says. Not the archived threads, nor a zone with no threads whose
/// directory is gone.
pub fn within(top: &Path, you: &str, running: &dyn Fn(&str) -> bool) -> Result<Within, String> {
    let known = zones::known();
    let top = known
        .iter()
        .find(|z| z.path == top)
        .ok_or_else(|| format!("bottle knows no zone at {}", top.display()))?;
    let asked = Asked {
        known: &known,
        bottles: bottles::load()?,
        you,
        running,
    };
    asked.zone(top)
}

/// The thread whose bottle is `you`, as `within` tells of it.
pub fn told(you: &str, running: &dyn Fn(&str) -> bool) -> Result<Told, String> {
    let (zone, thread) = of_bottle(you).ok_or("this bottle isn't a thread's")?;
    let asked = Asked {
        known: &[],
        bottles: bottles::load()?,
        you,
        running,
    };
    asked.thread(&zone, &thread, activity::last(you))
}

/// What's looked at of every zone.
struct Asked<'a> {
    known: &'a [Zone],
    bottles: BTreeMap<String, Bottle>,
    you: &'a str,
    running: &'a dyn Fn(&str) -> bool,
}

impl Asked<'_> {
    fn zone(&self, zone: &Zone) -> Result<Within, String> {
        let beneath = |of: &Zone, z: &Zone| z.path != of.path && z.path.starts_with(&of.path);
        let inside: Vec<&Zone> = self.known.iter().filter(|z| beneath(zone, z)).collect();
        let mut zones = Vec::new();
        for z in &inside {
            if inside.iter().any(|between| beneath(between, z)) {
                continue;
            }
            let found = self.zone(z)?;
            if z.path.exists() || !found.threads.is_empty() || !found.zones.is_empty() {
                zones.push(found);
            }
        }
        let mut threads: Vec<(Option<SystemTime>, Thread)> = all(zone)?
            .into_iter()
            .map(|t| (activity::last(&t.bottle), t))
            .collect();
        threads.sort_by(|(a, s), (b, t)| b.cmp(a).then(t.created.total_cmp(&s.created)));
        Ok(Within {
            zone: zone.called(self.known),
            threads: threads
                .iter()
                .map(|(active, t)| self.thread(zone, t, *active))
                .collect::<Result<_, _>>()?,
            zones,
        })
    }

    /// The thread, its agent last at work at `active`.
    fn thread(
        &self,
        zone: &Zone,
        thread: &Thread,
        active: Option<SystemTime>,
    ) -> Result<Told, String> {
        let bottle = self.bottles.get(&thread.bottle);
        let running = (self.running)(&thread.bottle);
        let takes = match bottle {
            Some(bottle) => crate::features::message_script(&bottle.features)?.is_some(),
            None => false,
        };
        Ok(Told {
            thread: thread.name.clone(),
            you: thread.bottle == self.you,
            goal: goal(zone, thread)?,
            active: active.map(minute),
            bottle: running.then(|| thread.bottle.clone()),
            takes_no_messages: running && !takes,
            claims: claims(zone, thread)?,
            // Those it has, or its next bottle would.
            permissions: match bottle {
                Some(bottle) => bottle.spec.permissions.clone(),
                None => thread.settings.spec(zone, Which::Own)?.permissions,
            },
        })
    }
}

/// `when`, as 2026-12-30T17:20Z.
fn minute(when: SystemTime) -> String {
    let seconds = when
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let at = OffsetDateTime::from_unix_timestamp(seconds).unwrap_or(OffsetDateTime::UNIX_EPOCH);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}Z",
        at.year(),
        u8::from(at.month()),
        at.day(),
        at.hour(),
        at.minute()
    )
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    #[test]
    fn a_time_is_told_to_the_minute() {
        let minute = |s| super::minute(UNIX_EPOCH + Duration::from_secs_f64(s));
        assert_eq!(minute(1_798_651_259.9), "2026-12-30T17:20Z");
        assert_eq!(minute(0.0), "1970-01-01T00:00Z");
    }
}
