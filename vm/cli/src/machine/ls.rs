//! `ls`: every machine, and what it was made with.

use std::{fs, io};

use bottle_formats::listing;

use super::lifecycle::Machine;
use super::machines;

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

pub(super) fn ls(args: &[String]) -> io::Result<()> {
    let rows = all();
    if args.iter().any(|a| a == "--json") {
        println!(
            "{}",
            serde_json::to_string(&rows).map_err(io::Error::other)?
        );
        return Ok(());
    }
    let mut table = vec![
        ["NAME", "STATE", "CPUS", "MEMORY", "LABELS"]
            .map(String::from)
            .to_vec(),
    ];
    for row in &rows {
        let (cpus, memory, labels) = match &row.made {
            Some(made) => (
                made.cpus.to_string(),
                format!("{}M", made.mem_mib),
                made.labels
                    .iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect::<Vec<_>>()
                    .join(","),
            ),
            None => Default::default(),
        };
        table.push(vec![
            row.name.clone(),
            row.state.to_string(),
            cpus,
            memory,
            labels,
        ]);
    }
    print_table(&table);
    Ok(())
}

/// `table`, its header first, each column as wide as its widest cell.
pub fn print_table(table: &[Vec<String>]) {
    let columns = table.first().map_or(0, Vec::len);
    let widths: Vec<usize> = (0..columns)
        .map(|i| table.iter().map(|r| r[i].len()).max().unwrap_or(0))
        .collect();
    for row in table {
        let line: Vec<String> = row
            .iter()
            .zip(&widths)
            .map(|(cell, width)| format!("{cell:width$}"))
            .collect();
        println!("{}", line.join("  ").trim_end());
    }
}
