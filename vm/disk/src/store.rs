//! A store of disks, by name: each one a sparse ext4 file, DIR/NAME.ext4, and what's known of it
//! beside it, DIR/NAME.json (Meta).
//!
//! A disk may have a **parent**, another disk here. Then what's on it is what was written over its
//! parent's **chain** (the parent, its parent, and so on), as an overlayfs upper over them, and it
//! only means something on top of that chain. So a disk with children never changes: one can only
//! be read under them. **Labels** are its maker's, kept and moved with it, and never read here.
//!
//! What's in use is the caller's to say: the store doesn't know what uses disks. Whatever has a disk
//! mounted (a machine) names it, and the store refuses what would change it from under that, or
//! delete it.
//!
//! Several processes use a store at once. What changes a disk is a [`Locked`] store's to do, and what
//! copies or sends one has it as [`Reading`]. Either is held first, then what's in use is asked, then
//! it's done, so nothing changes in between:
//!
//! ```text
//! let held = store.lock()?;
//! held.remove(name, &in_use()?)
//! ```

use std::collections::BTreeMap;
use std::fs::{self, File, TryLockError};
use std::io::{self, Read, Write};
use std::ops::Deref;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// Whose a new disk's root directory is: the uid and gid of bottle's user in its machines.
pub const OWNER: (u32, u32) = (1000, 1000);

/// What's known of a disk, beside it. One without it (made before there was any) has no parent
/// or labels, and was made when its file was.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Meta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub labels: BTreeMap<String, String>,
    /// When it was made, in milliseconds since 1970. (`made`: what a layer's note called it.)
    #[serde(default, alias = "made")]
    pub created: u64,
}

/// A disk there is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Disk {
    pub name: String,
    pub meta: Meta,
    /// How big it can grow.
    pub size_gib: u64,
    /// How much it takes up here, in bytes: its sparse file's blocks.
    pub used: u64,
}

/// Something that has a disk mounted, as the caller says: what it is, and whether it's running,
/// writing it now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct User {
    pub by: String,
    pub running: bool,
}

/// What's in use, by disk name: as the caller knows it.
pub type InUse = BTreeMap<String, User>;

/// The store in `dir`.
pub struct Store {
    pub dir: PathBuf,
}

use crate::other;

fn now() -> u64 {
    UNIX_EPOCH.elapsed().unwrap_or_default().as_millis() as u64
}

/// Whether `name` can be a disk's: letters, digits, . _ -, not starting with a dot.
pub fn is_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

/// `name`, as `path`, a dot file beside it: half made, and nobody's.
fn partial(path: &Path) -> PathBuf {
    let file = path.file_name().unwrap_or_default().to_string_lossy();
    path.with_file_name(format!(".{file}.{}", std::process::id()))
}

impl Store {
    pub fn new(dir: impl Into<PathBuf>) -> Store {
        Store { dir: dir.into() }
    }

    /// Disk `name`'s file, whether it's there or not.
    pub fn path(&self, name: &str) -> io::Result<PathBuf> {
        if !is_name(name) {
            return Err(other(format!(
                "{name:?}: not a disk's name (letters, digits, . _ -)"
            )));
        }
        Ok(self.dir.join(format!("{name}.ext4")))
    }

    fn meta_path(&self, name: &str) -> io::Result<PathBuf> {
        Ok(self.path(name)?.with_extension("json"))
    }

    /// Disk `name`'s file, which must be there.
    pub fn existing(&self, name: &str) -> io::Result<PathBuf> {
        let path = self.path(name)?;
        if !path.exists() {
            return Err(other(format!("no disk {name}")));
        }
        Ok(path)
    }

    pub fn exists(&self, name: &str) -> bool {
        self.path(name).is_ok_and(|p| p.exists())
    }

    /// What's known of disk `name`.
    pub fn meta(&self, name: &str) -> io::Result<Meta> {
        let path = self.meta_path(name)?;
        match fs::read(&path) {
            Ok(json) => {
                serde_json::from_slice(&json).map_err(|e| other(format!("{}: {e}", path.display())))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let file = fs::metadata(self.existing(name)?)?;
                let made = file.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                let created = made.duration_since(UNIX_EPOCH).unwrap_or_default();
                Ok(Meta {
                    created: created.as_millis() as u64,
                    ..Meta::default()
                })
            }
            Err(e) => Err(e),
        }
    }

    /// Every disk's name, but for those half made or half received (dot files).
    pub fn names(&self) -> io::Result<Vec<String>> {
        let entries = match fs::read_dir(&self.dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
            entries => entries?,
        };
        let mut names = Vec::new();
        for entry in entries {
            let path = entry?.path();
            if path.extension().is_none_or(|e| e != "ext4") {
                continue;
            }
            if let Some(name) = path.file_stem().and_then(|n| n.to_str())
                && is_name(name)
            {
                names.push(name.to_string());
            }
        }
        names.sort();
        Ok(names)
    }

    /// Every disk, by name.
    pub fn list(&self) -> io::Result<Vec<Disk>> {
        let mut disks = Vec::new();
        for name in self.names()? {
            // One deleted as this looks isn't there.
            let (Ok(file), Ok(meta)) = (fs::metadata(self.path(&name)?), self.meta(&name)) else {
                continue;
            };
            disks.push(Disk {
                name,
                meta,
                size_gib: file.len() >> 30,
                used: file.blocks() * 512,
            });
        }
        Ok(disks)
    }

    /// Disk `name` and those it's on: it, its parent, its parent's parent, and so on.
    pub fn chain(&self, name: &str) -> io::Result<Vec<String>> {
        let mut chain = vec![name.to_string()];
        let mut at = name.to_string();
        while let Some(parent) = self.meta(&at)?.parent {
            if chain.contains(&parent) {
                return Err(other(format!(
                    "disk {name}'s chain goes round, at {parent}"
                )));
            }
            if !self.exists(&parent) {
                return Err(other(format!("disk {at}'s parent, {parent}, isn't there")));
            }
            chain.push(parent.clone());
            at = parent;
        }
        Ok(chain)
    }

    /// The disks whose parent is `name`.
    pub fn children(&self, name: &str) -> io::Result<Vec<String>> {
        let mut children = Vec::new();
        for disk in self.list()? {
            if disk.meta.parent.as_deref() == Some(name) {
                children.push(disk.name);
            }
        }
        Ok(children)
    }

    /// Refuses anything to be made at `name`.
    fn vacant(&self, name: &str) -> io::Result<PathBuf> {
        let path = self.path(name)?;
        if path.exists() {
            return Err(other(format!("there's a disk {name} already")));
        }
        Ok(path)
    }

    /// The store, to change its disks: nothing else changes one, or takes one up (a machine made on
    /// it), until this is dropped. Waits for whoever has it. What's in use is only sure to stay so
    /// if it's asked while this is held.
    pub fn lock(&self) -> io::Result<Locked> {
        let name = self.dir.file_name().unwrap_or_default();
        let path = (self.dir).with_file_name(format!(".{}.lock", name.to_string_lossy()));
        if let Some(beside) = path.parent() {
            fs::create_dir_all(beside)?;
        }
        let held = File::create(path)?;
        held.lock()?;
        Ok(Locked {
            store: Store::new(&self.dir),
            _held: held,
        })
    }

    /// Disk `name`, to copy or send: nothing starts writing it (see writable) until this is dropped.
    /// Whether something is writing it already is only sure to stay so if it's asked while this is
    /// held.
    pub fn reading(&self, name: &str) -> io::Result<Reading> {
        let file = File::open(self.existing(name)?)?;
        match file.try_lock_shared() {
            Ok(()) => Ok(Reading {
                name: name.into(),
                file,
            }),
            Err(TryLockError::WouldBlock) => Err(other(format!(
                "disk {name} is about to be written: what has it mounted is starting"
            ))),
            Err(TryLockError::Error(e)) => Err(e),
        }
    }

    /// Refuses while disk `name` is being copied or sent. For what's about to write it, once it's
    /// in_use's to say that it runs: then either this sees who's reading it, or they see that.
    pub fn writable(&self, name: &str) -> io::Result<()> {
        match File::open(self.existing(name)?)?.try_lock() {
            Ok(()) => Ok(()),
            Err(TryLockError::WouldBlock) => Err(other(format!(
                "disk {name} is being copied or sent: try again once that's done"
            ))),
            Err(TryLockError::Error(e)) => Err(e),
        }
    }

    /// Makes disk `name` from `input`, a stream `send` wrote: there only once it's all there and
    /// checked. The store is locked only then, as a stream can take minutes.
    pub fn receive(&self, name: &str, input: impl Read) -> io::Result<()> {
        let path = self.vacant(name)?;
        fs::create_dir_all(&self.dir)?;
        let staged = partial(&path);
        crate::stream::receive(&staged, input)?;
        let meta = Meta {
            created: now(),
            ..Meta::default()
        };
        let kept = (|| {
            let held = self.lock()?;
            // Another may have been made since.
            held.vacant(name)?;
            held.set_meta(name, &meta)?;
            fs::rename(&staged, &path)
        })();
        kept.inspect_err(|_| {
            let _ = fs::remove_file(&staged);
        })
    }
}

/// A store nothing else changes while this is held (see Store::lock): what changes disks.
pub struct Locked {
    store: Store,
    _held: File,
}

impl Deref for Locked {
    type Target = Store;

    fn deref(&self) -> &Store {
        &self.store
    }
}

impl Locked {
    /// Writes what's known of disk `name`, whole or not at all.
    pub fn set_meta(&self, name: &str, meta: &Meta) -> io::Result<()> {
        let path = self.meta_path(name)?;
        let staged = partial(&path);
        fs::write(&staged, serde_json::to_vec_pretty(meta)?)?;
        fs::rename(&staged, &path)
    }

    /// Whether disk `name` can be a parent: it's clean (see bottle_disk::clean), and nothing
    /// has it mounted, which would write to it under its children.
    fn can_be_parent(&self, name: &str, in_use: &InUse) -> io::Result<()> {
        let path = self.existing(name)?;
        if let Some(user) = in_use.get(name) {
            return Err(other(format!(
                "disk {name} is mounted by {}: a disk on it needs it to stay as it is",
                user.by
            )));
        }
        if !crate::clean(&path)? {
            return Err(other(format!(
                "disk {name} wasn't left clean (what wrote it was killed, or crashed), so nothing \
                 can be on it"
            )));
        }
        Ok(())
    }

    /// Makes disk `name`, empty, able to grow to `gib`: on `parent`, if it's given, which
    /// is then what it's written over. Its root directory is OWNER's.
    pub fn create(
        &self,
        name: &str,
        gib: u64,
        parent: Option<&str>,
        labels: BTreeMap<String, String>,
        in_use: &InUse,
    ) -> io::Result<()> {
        let mke2fs = crate::mke2fs::program()?;
        let path = self.vacant(name)?;
        if gib == 0 {
            return Err(other("a disk's size is 1 GiB at least"));
        }
        if let Some(parent) = parent {
            self.can_be_parent(parent, in_use)?;
        }
        fs::create_dir_all(&self.dir)?;
        let meta = Meta {
            parent: parent.map(String::from),
            labels,
            created: now(),
        };
        // What's known of it first: it's there once its file is.
        self.set_meta(name, &meta)?;
        crate::mke2fs::owned(&mke2fs, &path, gib << 30, OWNER).inspect_err(|_| {
            let _ = fs::remove_file(self.meta_path(name).unwrap());
        })
    }

    /// Makes disk `name` a copy of `from`, on the same parent, with no labels.
    pub fn copy(&self, from: &Reading, name: &str, in_use: &InUse) -> io::Result<()> {
        from.not_running(in_use)?;
        let path = self.vacant(name)?;
        let meta = Meta {
            parent: self.meta(&from.name)?.parent,
            labels: BTreeMap::new(),
            created: now(),
        };
        // Its file under another name till it's all there.
        let staged = partial(&path);
        crate::copy::disk(&from.file, &staged)
            .map_err(|e| other(format!("copying disk {}: {e}", from.name)))?;
        self.set_meta(name, &meta)?;
        fs::rename(&staged, &path)
    }

    /// Sets labels `set` on disk `name`, and removes those named in `unset`.
    pub fn label(
        &self,
        name: &str,
        set: BTreeMap<String, String>,
        unset: &[String],
    ) -> io::Result<()> {
        let mut meta = self.meta(name)?;
        meta.labels.extend(set);
        meta.labels.retain(|k, _| !unset.contains(k));
        self.set_meta(name, &meta)
    }

    /// Lets disk `name` grow to `gib`: its filesystem grows to fit the next time it's mounted.
    /// Never smaller, and never one with children, which never changes.
    pub fn grow(&self, name: &str, gib: u64) -> io::Result<()> {
        let path = self.existing(name)?;
        if let Some(child) = self.children(name)?.first() {
            return Err(other(format!(
                "disk {name} is disk {child}'s parent, so it never changes"
            )));
        }
        let file = fs::OpenOptions::new().write(true).open(&path)?;
        let size = file.metadata()?.len();
        // Shrinking would take resize2fs and e2fsck, run here on a disk nothing has mounted, which
        // bottle doesn't ship yet: shipping them (about 1.2 MB a platform) is agreed, should disks
        // ever need to shrink.
        if gib << 30 < size {
            return Err(other(format!(
                "disk {name} is {} GiB, and a disk only grows",
                size >> 30
            )));
        }
        file.set_len(gib << 30)
    }

    /// Renames disk `from` to `to`: nothing may have it mounted, or be on it.
    pub fn rename(&self, from: &str, to: &str, in_use: &InUse) -> io::Result<()> {
        let source = self.existing(from)?;
        let target = self.vacant(to)?;
        self.unused(from, in_use)?;
        // What's known of it first: it's there once its file is.
        if self.meta_path(from)?.exists() {
            fs::rename(self.meta_path(from)?, self.meta_path(to)?)?;
        }
        fs::rename(source, target)
    }

    /// Refuses unless nothing has disk `name` mounted, or is on it.
    fn unused(&self, name: &str, in_use: &InUse) -> io::Result<()> {
        if let Some(user) = in_use.get(name) {
            return Err(other(format!(
                "disk {name} is mounted by {}: delete that first",
                user.by
            )));
        }
        let children = self.children(name)?;
        if !children.is_empty() {
            return Err(other(format!(
                "disk {name} is the parent of {}: delete {} first",
                children.join(", "),
                if children.len() == 1 { "it" } else { "them" }
            )));
        }
        Ok(())
    }

    /// Deletes disk `name`, unless something has it mounted, or is on it.
    pub fn remove(&self, name: &str, in_use: &InUse) -> io::Result<()> {
        let path = self.existing(name)?;
        self.unused(name, in_use)?;
        // Its file first: it's gone once that is.
        fs::remove_file(&path)?;
        match fs::remove_file(self.meta_path(name)?) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

/// A disk being read, which nothing starts writing while this is held (see Store::reading).
pub struct Reading {
    name: String,
    file: File,
}

impl Reading {
    /// Writes it to `out`, as a stream `receive` takes (stream).
    pub fn send(mut self, in_use: &InUse, out: &mut impl Write) -> io::Result<()> {
        self.not_running(in_use)?;
        crate::stream::send(&mut self.file, out)
    }

    /// Refuses if what has it mounted runs: it'd be read half written.
    fn not_running(&self, in_use: &InUse) -> io::Result<()> {
        let name = &self.name;
        match in_use.get(name).filter(|u| u.running) {
            Some(user) => Err(other(format!(
                "disk {name} is mounted by {}, which is running: stop it first",
                user.by
            ))),
            None => Ok(()),
        }
    }
}
