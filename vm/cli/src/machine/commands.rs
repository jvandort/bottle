//! What's done with a machine, by its name: made, started, configured, run in, stopped, and deleted.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};
use std::{fs, io, thread};

use bottle_agent_client::{Control, Start};
use bottle_formats::listing::{self, State};
use bottle_formats::policy::Policy;

use super::lifecycle::Machine;
use super::{Config, machines, other};

/// A machine to make.
pub struct New {
    /// Its disks, by name, each where it's mounted: its root at /.
    pub disks: Vec<(String, String)>,
    /// All of this machine's, unless it says: boot sees to it that the hypervisor has as many.
    pub cpus: u64,
    pub mem_mib: u32,
    pub env: Vec<(String, String)>,
    pub mounts: Vec<Mount>,
    /// What's run at each start.
    pub run: Vec<String>,
    pub user: Option<String>,
    pub workdir: Option<String>,
    pub labels: BTreeMap<String, String>,
    /// Its name, if this is None; empty for none.
    pub hostname: Option<String>,
    pub network: Option<Policy>,
    /// Whether it can run VMs of its own.
    pub nested: bool,
}

/// A directory of the host's, at `target` in a machine.
pub struct Mount {
    pub source: PathBuf,
    pub target: String,
    pub writable: bool,
}

impl Default for New {
    fn default() -> New {
        New {
            disks: Vec::new(),
            cpus: info_of().cpus,
            mem_mib: 2048,
            env: Vec::new(),
            mounts: Vec::new(),
            run: Vec::new(),
            user: None,
            workdir: None,
            labels: BTreeMap::new(),
            hostname: None,
            network: None,
            nested: false,
        }
    }
}

/// Makes machine `name`, stopped, on disks that are there. What it can't be is refused now, not
/// when it's started.
pub fn make(name: &str, new: New) -> io::Result<()> {
    let machine = Machine::new(name)?;
    let mut config = Config {
        disks: BTreeMap::new(),
        cpus: new.cpus.min(255) as u8,
        mem_mib: new.mem_mib,
        env: new.env,
        mounts: Vec::new(),
        writable: Vec::new(),
        run: Some(new.run).filter(|r| !r.is_empty()),
        user: new.user,
        workdir: new.workdir,
        labels: new.labels,
        hostname: new.hostname,
        nested: new.nested,
    };
    for mount in new.mounts {
        let source = fs::canonicalize(&mount.source)
            .map_err(|e| other(format!("{}: {e}", mount.source.display())))?;
        if mount.writable {
            config.writable.push(mount.target.clone());
        }
        config.mounts.push((source, mount.target));
    }
    // No other machine is made, or disk deleted, while this one's disks are looked at.
    let store = crate::disks::store().lock()?;
    if machine.exists() {
        return Err(other(format!("there's a machine {name} already")));
    }
    let in_use = crate::disks::in_use()?;
    for (disk, target) in &new.disks {
        let given = format!("--disk {disk}:{target}");
        store.existing(disk)?;
        if config.disks.contains_key(target) || config.disks.values().any(|d| d == disk) {
            return Err(other(format!("{given}: given twice")));
        }
        if let Some(user) = in_use.get(disk) {
            return Err(other(format!("disk {disk} is mounted by {}", user.by)));
        }
        if let Some(child) = store.children(disk)?.first() {
            return Err(other(format!(
                "disk {disk} is disk {child}'s parent, so it can't be mounted: it'd change under \
                 {child}. Make a disk on it instead"
            )));
        }
        if target != "/" && store.meta(disk)?.parent.is_some() {
            return Err(other(format!(
                "{given}: only the disk at / can be on others"
            )));
        }
        config.disks.insert(target.clone(), disk.clone());
    }
    let Some(root) = config.disks.get("/") else {
        return Err(other("a machine needs a disk at /: --disk DISK:/"));
    };
    let under = store.chain(root)?.len() - 1;
    crate::boot::room_for(config.mounts.len(), under + config.disks.len())?;
    fs::create_dir_all(&machine.dir)?;
    let made = (|| {
        if let Some(network) = &new.network {
            fs::write(machine.network(), serde_json::to_vec(network)?)?;
        }
        fs::write(
            machine.dir.join("config.json"),
            serde_json::to_vec_pretty(&config)?,
        )
    })();
    if made.is_err() {
        let _ = fs::remove_dir_all(&machine.dir);
    }
    made
}

/// Starts machine `name`. If it has no network of its own, every connection is allowed if `direct`,
/// else none.
pub fn start(name: &str, direct: bool) -> io::Result<()> {
    Machine::new(name)?.start(match direct {
        true => &crate::boot::Net::Direct,
        false => &crate::boot::Net::None,
    })
}

/// Starts machine `name` if it's stopped and has a network policy of its own, so needs nothing said
/// to start. One without stays as it is.
pub fn up(name: &str) -> io::Result<()> {
    Machine::new(name)?.up()
}

/// Stops machine `name`, if it runs. Its disks are kept.
pub fn stop(name: &str) -> io::Result<()> {
    Machine::new(name)?.stop()
}

/// Where machine `name` is. None if there's no such machine.
pub fn state(name: &str) -> io::Result<Option<State>> {
    Ok(Machine::new(name)?.state())
}

/// Runs `start` in machine `name`, which must be running, as the agent's client does (see run
/// there): its exit status, as a shell has it.
pub fn run(
    name: &str,
    start: Start,
    stdin: impl Read + Send + 'static,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
    controls: Receiver<Control>,
) -> io::Result<i32> {
    let machine = Machine::new(name)?;
    machine.must_exist()?;
    if !machine.running() {
        return Err(other(format!("{name} isn't running")));
    }
    bottle_agent_client::run(&machine.socket(), start, stdin, stdout, stderr, controls)
        .map(bottle_agent_client::status)
        .map_err(|e| other(e.to_string()))
}

/// `argv`, to run in machine `name` as the user, and in the directory, it was made with.
pub fn as_its_user(name: &str, argv: Vec<String>) -> io::Result<Start> {
    let machine = Machine::new(name)?;
    machine.must_exist()?;
    let config = machine.config()?;
    Ok(Start {
        argv,
        user: config.user,
        cwd: config.workdir,
        ..Start::default()
    })
}

/// What puts the tar on its stdin in `dir`, run in a machine: its agent, by whatever name, as it's
/// what starts this. As itself, root, not by that name, which a machine on nothing has no
/// /etc/passwd to find.
fn unpacking(dir: &str) -> Vec<String> {
    ["/proc/self/exe", "unpack", dir].map(String::from).into()
}

/// Puts the tar `tar` in `dir` in machine `name`, what's said of it on `said`.
pub fn unpack_from(
    name: &str,
    dir: &str,
    tar: impl Read + Send + 'static,
    said: &mut impl Write,
) -> io::Result<()> {
    let start = Start {
        argv: unpacking(dir),
        cwd: Some("/".into()),
        ..Start::default()
    };
    let (_, controls) = channel();
    let status = run(name, start, tar, &mut io::sink(), said, controls)?;
    match status {
        0 => Ok(()),
        _ => Err(other(format!(
            "unpacking into {dir} failed (exit {status})"
        ))),
    }
}

/// Whether machine `name` is there and running.
pub fn is_running(name: &str) -> bool {
    Machine::new(name).is_ok_and(|m| m.exists() && m.running())
}

/// The disks mounted in machines, running or not, their roots too: each one's machine and where
/// it's mounted there, by the disk's name.
pub fn mounted_disks() -> io::Result<BTreeMap<String, (String, String)>> {
    let mut mounted = BTreeMap::new();
    let Ok(entries) = fs::read_dir(machines()) else {
        return Ok(mounted);
    };
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(String::from) else {
            continue;
        };
        if let Ok(machine) = Machine::new(&name)
            && machine.exists()
        {
            for (target, disk) in machine.config()?.disks {
                mounted.insert(disk, (name.clone(), target));
            }
        }
    }
    Ok(mounted)
}

/// Deletes machine `name`, stopped first, or with `kill`, its VM killed. Its disks stay, for whoever
/// made them to delete.
pub fn delete_now(name: &str, kill: bool) -> io::Result<()> {
    let machine = Machine::new(name)?;
    machine.must_exist()?;
    if !kill {
        machine.stop()?;
    } else if let Some(pid) = machine.pid() {
        machine.kill(pid);
    }
    let _ = fs::remove_file(machine.socket());
    // Its config first: once that's gone, it's no machine. Its disks stay.
    let held = crate::disks::store().lock()?;
    fs::remove_file(machine.dir.join("config.json"))?;
    drop(held);
    fs::remove_dir_all(&machine.dir)?;
    // Its caching CA too (see bottle-net's ca): another machine of its name gets a new one.
    bottle_net::ca::forget(&machine.name)
}

/// What machine `name`'s VM's process and its console said, since it was last started.
pub fn logs_of(name: &str) -> io::Result<Vec<u8>> {
    let machine = Machine::new(name)?;
    machine.must_exist()?;
    let mut all = Vec::new();
    for name in ["boot.log", "console.log"] {
        let said = fs::read(machine.dir.join(name)).unwrap_or_default();
        all.extend(format!("{name}:\n").bytes());
        all.extend(&said);
        if !said.ends_with(b"\n") {
            all.push(b'\n');
        }
    }
    Ok(all)
}

/// What a stopped machine is to have from its next start. What's None stays as it is.
#[derive(Default)]
pub struct Changes {
    pub network: Option<Policy>,
    pub mem_mib: Option<u32>,
    /// Whether it can run VMs of its own.
    pub nested: Option<bool>,
}

/// Makes `changes` to machine `name`, stopped.
pub fn configure(name: &str, changes: Changes) -> io::Result<()> {
    let machine = Machine::new(name)?;
    machine.must_exist()?;
    if machine.running() {
        return Err(other(format!("{name} is running: stop it first")));
    }
    // Each whole or not at all, whatever ends this.
    let replace = |path: PathBuf, json: Vec<u8>| {
        let staged = machine.dir.join(".configuring.json");
        fs::write(&staged, json)?;
        fs::rename(staged, path)
    };
    if changes.mem_mib.is_some() || changes.nested.is_some() {
        let mut config = machine.config()?;
        config.mem_mib = changes.mem_mib.unwrap_or(config.mem_mib);
        config.nested = changes.nested.unwrap_or(config.nested);
        replace(
            machine.dir.join("config.json"),
            serde_json::to_vec_pretty(&config)?,
        )?;
    }
    match changes.network {
        Some(network) => replace(machine.network(), serde_json::to_vec(&network)?),
        None => Ok(()),
    }
}

/// This machine's memory (MiB) and cores, and where bottle-vm's things are on it ($BOTTLE_VM_HOME).
pub fn info_of() -> listing::Info {
    // SAFETY: sysconf has no preconditions.
    let (pages, page) = unsafe {
        (
            libc::sysconf(libc::_SC_PHYS_PAGES),
            libc::sysconf(libc::_SC_PAGESIZE),
        )
    };
    listing::Info {
        memory_mib: (pages.max(0) as u64 * page.max(0) as u64) >> 20,
        cpus: thread::available_parallelism().map_or(1, |n| n.get()) as u64,
        arch: std::env::consts::ARCH.into(),
        home: crate::home(),
    }
}
