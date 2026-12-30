//! Removing a zone, which only one with nothing in it can be.

use std::fs;
use std::path::Path;

use crate::lock::{Held, Lock};
use crate::notes;
use crate::zones::{self, Zone};

/// Forget the zone: its settings go, and its notes if there's nothing in them. Refused if it has
/// anything else, a thread (archived too) or notes with something in them, whatever's asked: that's
/// to be deleted for what it is. The directory it's of isn't touched.
pub fn remove_zone(zone: &Zone) -> Result<(), String> {
    if zone.path == zones::owned_path(zones::BROKER) {
        return Err("the broker's zone is bottle's own".into());
    }
    let dir = zone.directory();
    let failed = |e: std::io::Error| format!("{}: {e}", dir.display());
    let _held = zone.lock()?;
    let (mut threads, mut others) = (Vec::new(), Vec::new());
    let mut left = Vec::new();
    for entry in fs::read_dir(&dir).map_err(failed)? {
        let entry = entry.map_err(failed)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if zones::SETTINGS.contains(&name.as_str()) {
            continue;
        }
        if name == notes::REPO_STORE {
            if !notes::is_empty(&entry.path()) {
                others.push(format!("its notes, in {}", entry.path().display()));
            }
        } else if super::recorded(zone, &name).is_some() {
            threads.push(name);
        } else {
            match never_made(&entry.path())? {
                Some(held) => left.push((entry.path(), held)),
                None => others.push(entry.path().display().to_string()),
            }
        }
    }
    threads.sort();
    others.sort();
    if !threads.is_empty() {
        let named = threads.join(", ");
        others.insert(0, format!("its threads (archived ones too): {named}"));
    }
    if !others.is_empty() {
        return Err(format!(
            "{} isn't removed, as it still has {}",
            zone.path.display(),
            others.join("; ")
        ));
    }
    for (thread, _held) in &left {
        fs::remove_dir_all(thread).map_err(failed)?;
    }
    let store = dir.join(notes::REPO_STORE);
    if store.exists() {
        fs::remove_dir_all(&store).map_err(failed)?;
    }
    for file in zones::SETTINGS {
        match fs::remove_file(dir.join(file)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(failed(e)),
            _ => {}
        }
    }
    // Not all that's in it: something put there meanwhile is kept.
    fs::remove_dir(&dir).map_err(failed)?;
    crate::log::log!("threads", "{}: no longer a zone", zone.path.display());
    Ok(())
}

/// The lock of the thread whose directory `dir` is, if all that's there is what a start that failed
/// leaves of one never made: its lock, and notes with nothing in them. None if there's anything else,
/// or it's being made now.
fn never_made(dir: &Path) -> Result<Option<Held>, String> {
    let lock = dir.join(super::lock::FILE);
    if !lock.is_file() {
        return Ok(None);
    }
    let Some(held) = Lock::at(&lock).try_take("removed")? else {
        return Ok(None);
    };
    let failed = |e: std::io::Error| format!("{}: {e}", dir.display());
    for entry in fs::read_dir(dir).map_err(failed)? {
        let path = entry.map_err(failed)?.path();
        if path != lock && !(path == dir.join("notes") && notes::is_empty(&path)) {
            return Ok(None);
        }
    }
    Ok(Some(held))
}
