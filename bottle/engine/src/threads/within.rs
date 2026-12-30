//! The threads within a zone, as the agent of one that may message them is told of them.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Serialize;
use time::OffsetDateTime;

use crate::bottles::{self, Bottle};
use crate::zones::{self, Which, Zone};

use super::state::last_used;
use super::{Thread, all};

/// A zone, its threads, most recently active first, and the zones in it, each in the nearest one
/// around it.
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
    /// When it was last used, to the minute, in UTC.
    pub active: String,
    /// Its bottle's name, which a message goes to, if that's running.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bottle: Option<String>,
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
        let mut threads: Vec<(f64, Told)> = all(zone)?
            .iter()
            .map(|t| self.thread(zone, t))
            .collect::<Result<_, _>>()?;
        threads.sort_by(|(a, _), (b, _)| b.total_cmp(a));
        Ok(Within {
            zone: zone.called(self.known),
            threads: threads.into_iter().map(|(_, told)| told).collect(),
            zones,
        })
    }

    /// The thread, and when it was last used.
    fn thread(&self, zone: &Zone, thread: &Thread) -> Result<(f64, Told), String> {
        let bottle = self.bottles.get(&thread.bottle);
        let active = last_used(zone, thread, bottle);
        let told = Told {
            thread: thread.name.clone(),
            you: thread.bottle == self.you,
            active: minute(active),
            bottle: (self.running)(&thread.bottle).then(|| thread.bottle.clone()),
            // Those it has, or its next bottle would.
            permissions: match bottle {
                Some(bottle) => bottle.spec.permissions.clone(),
                None => thread.settings.spec(zone, Which::Own)?.permissions,
            },
        };
        Ok((active, told))
    }
}

/// `when`, in seconds, as 2026-12-30T17:20Z.
fn minute(when: f64) -> String {
    let at = OffsetDateTime::from_unix_timestamp(when as i64).unwrap_or(OffsetDateTime::UNIX_EPOCH);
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
    #[test]
    fn a_time_is_told_to_the_minute() {
        assert_eq!(super::minute(1_798_651_259.9), "2026-12-30T17:20Z");
        assert_eq!(super::minute(0.0), "1970-01-01T00:00Z");
    }
}
