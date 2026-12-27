//! Images: what a machine is made on. An image is disks, stacked by overlayfs when a machine boots
//! on them, each what one build changed on top of those below, with an environment and what runs
//! when a machine of it starts. Machines, and images, on the same disks share them, and the host's
//! cache of them.
//!
//! They're made with bottle-vm, which knows machines and disks. That a disk is an image, and how, is
//! in a label of the disk's ([`IMAGE`]), so nothing else needs keeping.
//!
//! - A build ([`Images::build`]) makes a machine on an image, or on a copy of its last disk, runs a
//!   `Recipe`'s steps in it, and keeps its disk.
//! - A registry's image ([`registry`]) is imported the same way, its layer unpacked in a machine on
//!   nothing.
//!
//! An image has a tag, its maker's name for what it's for. There can be several of one tag, and
//! which of them counts is its maker's to say, as is which are stale ([`sweep`]).

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, TryLockError};
use std::io;

use bottle_formats::image::Image;
use bottle_vm::disks;
use serde::{Deserialize, Serialize};

mod build;
pub mod oci;
pub mod registry;
mod stall;

pub use build::{Context, Images, Say, abandon, forget_left, named};

/// The label of a disk that's an image: how, as JSON ([`Kept`]).
const IMAGE: &str = "bottle.image";
/// The label of a machine that's a build's: the pid of what's building.
const BUILD: &str = "bottle.build";
/// The label an imported image has its reference in.
const PULLED: &str = "bottle.pulled";

/// An image, as its last disk's label has it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Kept {
    tag: String,
    /// The disks below it, bottom first, by name.
    lowers: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    entrypoint: Vec<String>,
    #[serde(default)]
    cmd: Vec<String>,
    #[serde(default)]
    labels: BTreeMap<String, String>,
}

/// Every image, oldest first. One a disk of is gone isn't one.
pub fn list() -> io::Result<Vec<Image>> {
    Ok(images_of(&disks::kept()?))
}

/// Keeps images from being swept for as long as it's held: from finding one, or starting to build
/// it, to there being a machine on it.
pub struct Using {
    _lock: File,
}

fn lock_file() -> io::Result<File> {
    let home = bottle_vm::home();
    std::fs::create_dir_all(&home)?;
    let path = home.join("images.lock");
    let file = File::options().create(true).append(true).open(&path);
    file.map_err(|e| other(format!("{}: {e}", path.display())))
}

pub fn using() -> io::Result<Using> {
    let lock = lock_file()?;
    lock.lock_shared()?;
    Ok(Using { _lock: lock })
}

/// Deletes the images named in `stale`, and the disks no image is left on: but not one that a
/// machine is on, or that's under an image that stays. The names of the images it deleted. While
/// something is using images it deletes none.
pub fn sweep(stale: &[String]) -> io::Result<Vec<String>> {
    let lock = lock_file()?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Ok(vec![]),
        Err(TryLockError::Error(e)) => return Err(e),
    }
    let disks = disks::kept()?;
    let images = images_of(&disks);
    let mut deleted = Vec::new();
    for name in unneeded(&disks, &images, stale) {
        // One by one: one that a machine was just made on stays, and the rest still go.
        if disks::remove(name).is_ok() && images.iter().any(|i| i.name == name && !i.tag.is_empty())
        {
            deleted.push(name.to_string());
        }
    }
    Ok(deleted)
}

/// The disks nothing needs once the images named in `stale` go.
fn unneeded<'a>(disks: &'a [disks::Disk], images: &[Image], stale: &[String]) -> Vec<&'a str> {
    let needed: BTreeSet<&str> = images
        .iter()
        .filter(|i| !i.tag.is_empty() && !stale.contains(&i.name))
        .flat_map(|i| i.disks.iter().map(String::as_str))
        .collect();
    disks
        .iter()
        .filter(|d| !d.used && ours(d) && !needed.contains(d.name.as_str()))
        .map(|d| d.name.as_str())
        .collect()
}

fn images_of(disks: &[disks::Disk]) -> Vec<Image> {
    let there: BTreeSet<&str> = disks.iter().map(|d| d.name.as_str()).collect();
    let mut images: Vec<Image> = disks
        .iter()
        .filter_map(|d| {
            let kept: Kept = serde_json::from_str(d.labels.get(IMAGE)?).ok()?;
            let mut names = kept.lowers;
            if !names.iter().all(|l| there.contains(l.as_str())) {
                return None;
            }
            names.push(d.name.clone());
            Some(Image {
                name: d.name.clone(),
                tag: kept.tag,
                disks: names,
                env: kept.env,
                entrypoint: kept.entrypoint,
                cmd: kept.cmd,
                labels: kept.labels,
                made: d.made,
            })
        })
        .collect();
    images.sort_by(|a, b| (a.made, &a.name).cmp(&(b.made, &b.name)));
    images
}

/// Whether `disk` is an image's, or was one when bottle-vm built them: named by a hash, as only
/// theirs are. Anyone else's is left alone.
fn ours(disk: &disks::Disk) -> bool {
    let hashed = disk.name.len() == 32 && disk.name.bytes().all(|b| b.is_ascii_hexdigit());
    disk.labels.contains_key(IMAGE) || (hashed && disk.made == 0)
}

fn other(message: impl Into<String>) -> io::Error {
    io::Error::other(message.into())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| a.to_string()).collect()
    }

    fn disk(name: &str, tag: Option<&str>, lowers: &[&str], made: u64, used: bool) -> disks::Disk {
        let label = tag.map(|tag| {
            let kept = Kept {
                tag: tag.into(),
                lowers: strings(lowers),
                ..Kept::default()
            };
            (IMAGE.to_string(), serde_json::to_string(&kept).unwrap())
        });
        disks::Disk {
            name: name.into(),
            made,
            used,
            labels: label.into_iter().collect(),
        }
    }

    #[test]
    fn images_are_listed_oldest_first_and_one_without_its_disks_isnt_one() {
        let images = images_of(&[
            disk("new", Some("t"), &["base"], 3, false),
            disk("old", Some("t"), &["base"], 2, false),
            disk("base", Some(""), &[], 1, false),
            disk("newer", Some("t"), &["gone"], 4, false),
            disk("mine", None, &[], 5, false),
        ]);
        let names: Vec<&str> = images.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["base", "old", "new"]);
        assert_eq!(images[2].disks, ["base", "new"]);
        assert_eq!(images[2].below(), ["base"]);
    }

    #[test]
    fn a_sweep_leaves_what_isnt_stale_used_under_either_or_someone_elses() {
        let before = "0123456789abcdef0123456789abcdef";
        let disks = [
            // From when bottle-vm built images: no label of ours.
            disk(before, None, &[], 0, false),
            disk("debian", Some(""), &[], 1, false),
            disk("base", Some("base"), &["debian"], 2, false),
            disk("tools", Some("tools"), &["debian", "base"], 3, false),
            disk("stale", Some("stale"), &["debian", "base"], 4, false),
            disk("running", Some("stale"), &["debian", "base"], 5, true),
            disk("debian-before", Some(""), &[], 6, false),
            disk("mine", None, &[], 7, false),
        ];
        let images = images_of(&disks);
        // Not base: it's under one that stays.
        let gone = unneeded(&disks, &images, &strings(&["base", "stale", "running"]));
        assert_eq!(gone, [before, "stale", "debian-before"]);
    }
}
