//! The disks machines mount: bottle-disk's store, in $BOTTLE_VM_HOME/disks, told what machines have
//! mounted, so it changes and deletes none from under them.
//!
//!     bottle-vm disk create NAME --size GIB [--parent DISK] [--label NAME=VALUE]...
//!     bottle-vm disk label NAME [NAME=VALUE]... [--unset NAME]...
//!     bottle-vm disk grow NAME --size GIB
//!     bottle-vm disk rm NAME...
//!     bottle-vm disk ls [--json]
//!     bottle-vm disk send NAME > STREAM
//!     bottle-vm disk receive NAME < STREAM
//!
//! A disk is an ext4 filesystem, a sparse file: its size is how big it can grow, and it takes up only
//! what's written to it. What's deleted in it is given back as it goes, as the guest mounts every
//! disk with `discard` and trims it as it mounts and unmounts it (bottle-agent's mount_disk). It
//! only grows: `grow` makes the file bigger, and the guest grows the filesystem to fit the next time
//! it mounts it. One `create` makes is empty, its root directory its machine's user's (UID 1000,
//! which bottle's base image gives genie).
//!
//! A disk made with `--parent` is on that disk: mounted at / in a machine, it's overlayfs's upper,
//! over its parent's chain, read-only under it. A disk with children never changes, so no machine
//! can mount it, and none is deleted, grown or renamed. Labels are their maker's: kept with the disk,
//! and never read here.
//!
//! A machine's disks are there before it and after it: deleting it deletes none. `rm` refuses one a
//! machine has mounted, as `send` does one whose machine runs. `send` writes a disk as a
//! stream, for `receive` to make it again elsewhere (bottle_disk::stream).

use std::collections::BTreeMap;
use std::fs::File;
use std::io;
use std::path::PathBuf;
use std::process::ExitCode;

use bottle_disk::store::{InUse, Store, User};
use bottle_formats::listing;

use crate::FAILED;
use crate::machine::{self, other};

pub const USAGE: &str = "disk create NAME --size GIB [--parent DISK] [--label NAME=VALUE]... \
                         | disk label NAME [NAME=VALUE]... [--unset NAME]... \
                         | disk grow NAME --size GIB | disk rm NAME... | disk ls [--json] \
                         | disk send NAME | disk receive NAME";

/// Where disks are.
pub(crate) fn dir() -> PathBuf {
    crate::home().join("disks")
}

/// The store of disks here.
pub fn store() -> Store {
    Store::new(dir())
}

/// Held while what's mounted is looked at and acted on: a machine made, or a disk changed or
/// deleted. Released as it's dropped.
pub fn lock() -> io::Result<File> {
    std::fs::create_dir_all(crate::home())?;
    let file = File::create(crate::home().join(".disks.lock"))?;
    file.lock()?;
    Ok(file)
}

/// Makes disk `name`, empty, able to grow to `gib`, on `parent` if it's given (see the store's
/// create).
pub fn create(
    name: &str,
    gib: u64,
    parent: Option<&str>,
    labels: BTreeMap<String, String>,
) -> io::Result<()> {
    let mke2fs = crate::mke2fs()?;
    let _held = lock()?;
    store().create(&mke2fs, name, gib, parent, labels, &in_use()?)
}

/// Makes disk `name` a copy of `from`, on its parent, with no labels.
pub fn copy(from: &str, name: &str) -> io::Result<()> {
    let _held = lock()?;
    store().copy(from, name, &in_use()?)
}

/// Renames disk `from` to `to`, which no machine has mounted, or is on.
pub fn rename(from: &str, to: &str) -> io::Result<()> {
    let _held = lock()?;
    store().rename(from, to, &in_use()?)
}

/// Deletes disk `name`, unless a machine has it mounted, or another disk is on it.
pub fn remove(name: &str) -> io::Result<()> {
    let _held = lock()?;
    store().remove(name, &in_use()?)
}

/// The disks machines have mounted, running or not, by name.
pub fn in_use() -> io::Result<InUse> {
    Ok(machine::mounted_disks()?
        .into_iter()
        .map(|(disk, (machine, _))| {
            let user = User {
                by: format!("machine {machine}"),
                running: machine::is_running(&machine),
            };
            (disk, user)
        })
        .collect())
}

/// Every disk here, by name, with the machine that has it mounted, if one does.
pub fn list() -> io::Result<Vec<listing::Disk>> {
    let mounted = machine::mounted_disks()?;
    let disks = store().list()?;
    Ok(disks
        .into_iter()
        .map(|d| {
            let (machine, target) = match mounted.get(&d.name) {
                Some((machine, target)) => (Some(machine.clone()), Some(target.clone())),
                None => (None, None),
            };
            listing::Disk {
                name: d.name,
                parent: d.meta.parent,
                labels: d.meta.labels,
                created: d.meta.created,
                size_gib: d.size_gib,
                used: d.used,
                machine,
                target,
            }
        })
        .collect())
}

/// What `disk` commands' options say, and bottle-runner's `build` and `oci pull`: a size, a parent
/// or a disk to copy, labels to set, and ones to unset.
#[derive(Default)]
pub struct Options {
    pub gib: Option<u64>,
    pub parent: Option<String>,
    pub copy: Option<String>,
    pub labels: BTreeMap<String, String>,
    pub unset: Vec<String>,
}

impl Options {
    /// `args`, which may be only the options `allowed`, and bare NAME=VALUEs if that has "=".
    pub fn given(args: &[&str], allowed: &[&str]) -> io::Result<Options> {
        let mut options = Options::default();
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let mut value = || {
                args.next()
                    .map(|v| v.to_string())
                    .ok_or_else(|| other(format!("{arg} needs a value")))
            };
            let pair = |v: &str| match v.split_once('=') {
                Some((k, v)) if !k.is_empty() => Ok((k.to_string(), v.to_string())),
                _ => Err(other(format!("{v}: not NAME=VALUE"))),
            };
            let may = |flag: &str| allowed.contains(&flag);
            match *arg {
                "--size" if may("--size") => {
                    let given = value()?;
                    let gib = (given
                        .strip_suffix(['G', 'g'])
                        .unwrap_or(&given)
                        .parse::<u64>())
                    .map_err(|_| other(format!("--size {given}: not a number of GiB")))?;
                    options.gib = Some(gib);
                }
                "--parent" if may("--parent") => options.parent = Some(value()?),
                "--copy" if may("--copy") => options.copy = Some(value()?),
                "--label" if may("--label") => options.labels.extend([pair(&value()?)?]),
                "--unset" if may("--unset") => options.unset.push(value()?),
                bare if may("=") && !bare.starts_with('-') => options.labels.extend([pair(bare)?]),
                flag => return Err(other(format!("unknown option {flag}"))),
            }
        }
        Ok(options)
    }

    pub fn size(&self) -> io::Result<u64> {
        self.gib
            .ok_or_else(|| other("--size GIB is needed: how big the disk can grow"))
    }
}

/// `disk ...`: one of the commands above.
pub fn main(args: impl Iterator<Item = String>) -> ExitCode {
    let args: Vec<String> = args.collect();
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let store = store();
    let done = (|| match words.as_slice() {
        ["create", name, rest @ ..] => {
            let o = Options::given(rest, &["--size", "--parent", "--label"])?;
            create(name, o.size()?, o.parent.as_deref(), o.labels)
        }
        ["label", name, rest @ ..] => {
            let o = Options::given(rest, &["--unset", "="])?;
            store.label(name, o.labels, &o.unset)
        }
        ["grow", name, rest @ ..] => {
            let o = Options::given(rest, &["--size"])?;
            let _held = lock()?;
            store.grow(name, o.size()?)
        }
        ["rm", names @ ..] if !names.is_empty() => {
            let _held = lock()?;
            let in_use = in_use()?;
            names
                .iter()
                .try_for_each(|name| store.remove(name, &in_use))
        }
        ["ls", "--json"] => {
            println!(
                "{}",
                serde_json::to_string(&list()?).map_err(io::Error::other)?
            );
            Ok(())
        }
        ["ls"] => {
            let mut table = vec![
                ["NAME", "PARENT", "SIZE", "USED", "MOUNTED"]
                    .map(String::from)
                    .to_vec(),
            ];
            for d in list()? {
                let mounted = match (&d.machine, &d.target) {
                    (Some(machine), Some(target)) => format!("{machine}:{target}"),
                    _ => String::new(),
                };
                table.push(vec![
                    d.name,
                    d.parent.unwrap_or_default(),
                    format!("{}G", d.size_gib),
                    bottle_formats::listing::short_size(d.used),
                    mounted,
                ]);
            }
            machine::print_table(&table);
            Ok(())
        }
        ["send", name] => store.send(
            name,
            &in_use()?,
            &mut io::BufWriter::with_capacity(1 << 20, io::stdout().lock()),
        ),
        ["receive", name] => store.receive(name, io::stdin().lock()),
        _ => Err(io::Error::new(io::ErrorKind::InvalidInput, USAGE)),
    })();
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) if e.kind() == io::ErrorKind::InvalidInput => {
            eprintln!("bottle-vm: usage: bottle-vm {USAGE}");
            ExitCode::from(FAILED)
        }
        // Whoever read it stopped, and says why.
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => ExitCode::from(FAILED),
        Err(e) => {
            eprintln!("bottle-vm: {e}");
            ExitCode::from(FAILED)
        }
    }
}
