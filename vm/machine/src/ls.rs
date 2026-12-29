//! Every machine, and what it was made with.

use std::fs;

use bottle_formats::listing;

use crate::lifecycle::Machine;
use crate::machines;

/// Every machine, by name.
pub fn all() -> Vec<listing::Machine> {
    let mut found = Vec::new();
    if let Ok(entries) = fs::read_dir(machines()) {
        for entry in entries.flatten() {
            let Some(name) = entry.file_name().to_str().map(String::from) else {
                continue;
            };
            if let Ok(machine) = Machine::new(&name)
                && let Some(state) = machine.state()
            {
                found.push((name, state, machine.config().ok()));
            }
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    found
        .into_iter()
        .map(|(name, state, config)| listing::Machine {
            name,
            state,
            made: config.map(|config| listing::Made {
                cpus: config.cpus,
                mem_mib: config.mem_mib,
                disks: config.disks,
                labels: config.labels,
            }),
        })
        .collect()
}
