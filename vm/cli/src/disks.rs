//! Disks kept apart from any machine, for machines to be made on: read-only under a machine's own
//! (`New::disks`), or copied to start its own (`New::from`).
//!
//! A disk is $BOTTLE_VM_HOME/stages/DISK.ext4, and DISK.json its labels, which are its keeper's and
//! not read here, and when it was kept.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;
use std::{fs, io};

use serde::{Deserialize, Serialize};

use crate::machine::{self, other};

/// A kept disk.
#[derive(Clone, Debug)]
pub struct Disk {
    pub name: String,
    /// When it was kept, in milliseconds since 1970: 0 if that isn't known.
    pub made: u64,
    /// Whether a machine is on it, running or not.
    pub used: bool,
    /// Its keeper's.
    pub labels: BTreeMap<String, String>,
}

/// What's kept beside a disk. One from when bottle-vm built images has more, which isn't read.
#[derive(Default, Serialize, Deserialize)]
struct Note {
    #[serde(default)]
    labels: BTreeMap<String, String>,
    /// Milliseconds since 1970.
    #[serde(default)]
    made: u64,
}

fn dir() -> PathBuf {
    crate::home().join("stages")
}

fn note_of(disk: &Path) -> PathBuf {
    disk.with_extension("json")
}

/// Disk `name`'s file, whether it's there or not.
fn named(name: &str) -> io::Result<PathBuf> {
    if !machine::is_name(name) {
        return Err(other(format!(
            "{name:?}: not a disk's name (letters, digits, . _ -)"
        )));
    }
    Ok(dir().join(format!("{name}.ext4")))
}

/// The file of `disk`, a kept one's name or a path to one.
pub fn find(disk: &str) -> io::Result<PathBuf> {
    if disk.contains('/') {
        return fs::canonicalize(disk).map_err(|e| other(format!("{disk}: {e}")));
    }
    let path = named(disk)?;
    if !path.exists() {
        return Err(other(format!("no disk {disk}")));
    }
    Ok(path)
}

/// What a machine's disk at `path` is called: its name, if it's kept here, else the path.
pub fn name_of(path: &Path) -> String {
    match (path.parent(), path.file_stem()) {
        (Some(parent), Some(stem)) if parent == dir() => stem.to_string_lossy().into_owned(),
        _ => path.display().to_string(),
    }
}

/// Makes machine `machine`'s own disk a kept one, `disk`, with `labels`, and the machine is gone: what
/// the machine changed, to put under others with the disks it was on. It's stopped first, if it runs,
/// and refused unless its disk was left clean.
pub fn keep(machine: &str, disk: &str, labels: BTreeMap<String, String>) -> io::Result<()> {
    let path = named(disk)?;
    if path.exists() {
        return Err(other(format!("there's a disk {disk} already")));
    }
    let made = UNIX_EPOCH.elapsed().unwrap_or_default().as_millis() as u64;
    let note = serde_json::to_vec_pretty(&Note { labels, made }).map_err(io::Error::other)?;
    machine::give_up(machine, |own| {
        fs::create_dir_all(dir())?;
        // The note first: a disk is there once it has both.
        let note_path = note_of(&path);
        let partial = path.with_file_name(format!(".{disk}.json.{}", std::process::id()));
        fs::write(&partial, note)?;
        fs::rename(&partial, &note_path)?;
        fs::rename(own, &path)
    })
}

/// The kept disks, oldest first.
pub fn kept() -> io::Result<Vec<Disk>> {
    let entries = match fs::read_dir(dir()) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
        entries => entries?,
    };
    let used = in_use()?;
    let mut disks = Vec::new();
    for entry in entries {
        let path = entry?.path();
        let name = path.file_stem().and_then(|n| n.to_str()).map(String::from);
        let Some(name) = name.filter(|n| machine::is_name(n)) else {
            continue;
        };
        if path.extension().is_none_or(|e| e != "ext4") {
            continue;
        }
        // One being removed has none, or is gone itself.
        let Ok(note) = fs::read(note_of(&path)) else {
            continue;
        };
        if !path.exists() {
            continue;
        }
        let note: Note = serde_json::from_slice(&note)
            .map_err(|e| other(format!("{}: {e}", note_of(&path).display())))?;
        disks.push(Disk {
            used: used.contains(&fs::canonicalize(&path).unwrap_or(path)),
            name,
            made: note.made,
            labels: note.labels,
        });
    }
    disks.sort_by(|a, b| (a.made, &a.name).cmp(&(b.made, &b.name)));
    Ok(disks)
}

/// The disks machines are on, running or not.
fn in_use() -> io::Result<BTreeSet<PathBuf>> {
    let disks = machine::disks_in_use()?.into_iter();
    Ok(disks.map(|d| fs::canonicalize(&d).unwrap_or(d)).collect())
}

/// Deletes kept disk `disk`, unless a machine is on it.
pub fn remove(disk: &str) -> io::Result<()> {
    let path = named(disk)?;
    if !path.exists() {
        return Err(other(format!("no disk {disk}")));
    }
    if in_use()?.contains(&fs::canonicalize(&path)?) {
        return Err(other(format!("a machine is on disk {disk}")));
    }
    fs::remove_file(&path)?;
    let _ = fs::remove_file(note_of(&path));
    Ok(())
}
