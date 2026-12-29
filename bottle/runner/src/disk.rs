//! `disk ...`: bottle-disk's store of the disks machines here mount, told by bottle-vm which those are,
//! so it changes and deletes none from under them.
//!
//!     bottle-runner disk create NAME --size GIB [--parent DISK] [--label NAME=VALUE]...
//!     bottle-runner disk label NAME [NAME=VALUE]... [--unset NAME]...
//!     bottle-runner disk grow NAME --size GIB
//!     bottle-runner disk rm NAME...
//!     bottle-runner disk ls [--json]
//!     bottle-runner disk send NAME > STREAM
//!     bottle-runner disk receive NAME < STREAM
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
use std::io;

use bottle_formats::listing;
use bottle_vm::disks::{self, in_use};
use bottle_vm::machine;

use crate::{other, table};

const USAGE: &str = "disk create NAME --size GIB [--parent DISK] [--label NAME=VALUE]... \
                         | disk label NAME [NAME=VALUE]... [--unset NAME]... \
                         | disk grow NAME --size GIB | disk rm NAME... | disk ls [--json] \
                         | disk send NAME | disk receive NAME";

/// Every disk here, by name, with the machine that has it mounted, if one does.
pub fn list() -> io::Result<Vec<listing::Disk>> {
    let mounted = machine::mounted_disks()?;
    let there = disks::store().list()?;
    Ok(there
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

/// What `disk` commands' options say, and those of `build` and `oci pull`: a size, a parent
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

/// `disk ARGS`: one of the commands above.
pub fn main(args: &[String]) -> io::Result<()> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let store = disks::store();
    match words.as_slice() {
        ["create", name, rest @ ..] => {
            let o = Options::given(rest, &["--size", "--parent", "--label"])?;
            let (gib, held) = (o.size()?, store.lock()?);
            held.create(name, gib, o.parent.as_deref(), o.labels, &in_use()?)
        }
        ["label", name, rest @ ..] => {
            let o = Options::given(rest, &["--unset", "="])?;
            store.lock()?.label(name, o.labels, &o.unset)
        }
        ["grow", name, rest @ ..] => {
            let o = Options::given(rest, &["--size"])?;
            store.lock()?.grow(name, o.size()?)
        }
        ["rm", names @ ..] if !names.is_empty() => {
            let held = store.lock()?;
            let in_use = in_use()?;
            names.iter().try_for_each(|name| held.remove(name, &in_use))
        }
        ["ls", "--json"] => {
            println!("{}", serde_json::to_string(&list()?)?);
            Ok(())
        }
        ["ls"] => {
            print_list(list()?);
            Ok(())
        }
        ["send", name] => {
            let disk = store.reading(name)?;
            let mut out = io::BufWriter::with_capacity(1 << 20, io::stdout().lock());
            disk.send(&in_use()?, &mut out)
        }
        ["receive", name] => store.receive(name, io::stdin().lock()),
        _ => Err(other(format!("usage: bottle-runner {USAGE}"))),
    }
}

/// `listed`, as a table.
fn print_list(listed: Vec<listing::Disk>) {
    let mut table = vec![
        ["NAME", "PARENT", "SIZE", "USED", "MOUNTED"]
            .map(String::from)
            .to_vec(),
    ];
    for d in listed {
        let mounted = match (&d.machine, &d.target) {
            (Some(machine), Some(target)) => format!("{machine}:{target}"),
            _ => String::new(),
        };
        table.push(vec![
            d.name,
            d.parent.unwrap_or_default(),
            format!("{}G", d.size_gib),
            listing::short_size(d.used),
            mounted,
        ]);
    }
    table::print(&table);
}
