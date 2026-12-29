//! The machine commands: create, start, configure, status, exec, delete, info.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::mpsc::{Receiver, channel};
use std::{fs, io, thread};

use bottle_agent_client::{Control, Start};
use bottle_formats::listing;
use bottle_formats::policy::Policy;

use crate::FAILED;

use super::lifecycle::Machine;
use super::{Config, USAGE, machines, other};

/// A machine to make: what `create` is told.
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

impl New {
    /// What `create`'s options, `args`, say.
    pub fn given(args: &[String]) -> io::Result<New> {
        let mut new = New::default();
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let mut value = || {
                args.next()
                    .cloned()
                    .ok_or_else(|| other(format!("{arg} needs a value")))
            };
            let number = |v: String| {
                v.parse::<u64>()
                    .map_err(|_| other(format!("{arg} {v}: not a number")))
            };
            let pair = |v: String| match v.split_once('=') {
                Some((k, v)) => Ok((k.to_string(), v.to_string())),
                None => Err(other(format!("{arg} {v}: not NAME=VALUE"))),
            };
            match arg.as_str() {
                "--disk" => {
                    let given = value()?;
                    match given.split_once(':') {
                        Some((name, target)) if !name.is_empty() && target.starts_with('/') => {
                            new.disks.push((name.into(), target.into()));
                        }
                        _ => return Err(other(format!("--disk {given}: not DISK:TARGET"))),
                    }
                }
                "--cpus" => new.cpus = number(value()?)?,
                "--mem" => new.mem_mib = number(value()?)? as u32,
                "-e" => new.env.push(pair(value()?)?),
                "--user" => new.user = Some(value()?),
                "--workdir" => new.workdir = Some(value()?),
                "--network" => new.network = Some(crate::boot::policy_given(&value()?)?),
                "--nested" => new.nested = true,
                "--label" => new.labels.extend([pair(value()?)?]),
                // Read-only, unless it says :rw.
                "-v" => {
                    let given = value()?;
                    let (spec, writable) = match given.strip_suffix(":rw") {
                        Some(spec) => (spec, true),
                        None => (given.strip_suffix(":ro").unwrap_or(&given), false),
                    };
                    let (source, target) = spec
                        .rsplit_once(':')
                        .ok_or_else(|| other(format!("-v {given}: not SOURCE:TARGET[:ro|:rw]")))?;
                    new.mounts.push(Mount {
                        source: source.into(),
                        target: target.into(),
                        writable,
                    });
                }
                "--" => new.run = args.by_ref().cloned().collect(),
                other_arg => return Err(other(format!("unknown option {other_arg}"))),
            }
        }
        Ok(new)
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
    let _held = crate::disks::lock()?;
    if machine.exists() {
        return Err(other(format!("there's a machine {name} already")));
    }
    let store = crate::disks::store();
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
pub fn start_now(name: &str, direct: bool) -> io::Result<()> {
    Machine::new(name)?.start(match direct {
        true => &crate::boot::Net::Direct,
        false => &crate::boot::Net::None,
    })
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
    let config = Machine::new(name)?.config()?;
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

/// `start NAME [--net-direct]`: the network is its policy's, if it has one; else the start's.
pub(super) fn start(machine: &Machine, args: &[String]) -> io::Result<()> {
    let mut net = crate::boot::Net::None;
    let mut given = args.iter();
    while let Some(arg) = given.next() {
        match net.take(arg, || given.next().cloned()) {
            Some(taken) => taken.map_err(other)?,
            None => return Err(other(format!("unknown option {arg}"))),
        }
    }
    machine.start(&net)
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

pub(super) fn delete(machine: &Machine, args: &[String]) -> io::Result<()> {
    if let Some(arg) = args.iter().find(|a| *a != "-f") {
        machine.must_exist()?;
        return Err(other(format!("unknown option {arg}")));
    }
    delete_now(&machine.name, !args.is_empty())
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
    let held = crate::disks::lock()?;
    fs::remove_file(machine.dir.join("config.json"))?;
    drop(held);
    fs::remove_dir_all(&machine.dir)?;
    // Its caching CA too (see bottle-net's ca): another machine of its name gets a new one.
    bottle_net::ca::forget(&machine.name)
}

/// `configure NAME [--network FILE|-] [--mem MIB] [--nested|--no-nested]`: what a stopped machine
/// has from its next start: another network policy (its creator's, when what it was made with
/// changes), other memory, or VMs of its own or not. What isn't given stays as it is.
pub(super) fn configure(machine: &Machine, args: &[String]) -> io::Result<()> {
    let (mut network, mut mem_mib, mut nested) = (None, None, None);
    let mut given = args.iter();
    while let Some(arg) = given.next() {
        let mut value = || {
            given
                .next()
                .ok_or_else(|| other(format!("{arg} needs a value")))
        };
        match arg.as_str() {
            "--network" => network = Some(value()?),
            "--mem" => {
                let mib = value()?;
                let parsed = mib.parse::<u32>().ok().filter(|mib| *mib > 0);
                mem_mib = Some(parsed.ok_or_else(|| other(format!("--mem {mib}: not MiB")))?);
            }
            "--nested" => nested = Some(true),
            "--no-nested" => nested = Some(false),
            _ => return Err(other(format!("unknown option {arg}"))),
        }
    }
    if args.is_empty() {
        return Err(other(
            "configure takes --network FILE|-, --mem MIB, --nested, or --no-nested",
        ));
    }
    machine.must_exist()?;
    if machine.running() {
        return Err(other(format!("{} is running: stop it first", machine.name)));
    }
    let network = network.map(|n| crate::boot::policy_given(n)).transpose()?;
    // Each whole or not at all, whatever ends this.
    let replace = |path: PathBuf, json: Vec<u8>| {
        let staged = machine.dir.join(".configuring.json");
        fs::write(&staged, json)?;
        fs::rename(staged, path)
    };
    if mem_mib.is_some() || nested.is_some() {
        let mut config = machine.config()?;
        config.mem_mib = mem_mib.unwrap_or(config.mem_mib);
        config.nested = nested.unwrap_or(config.nested);
        replace(
            machine.dir.join("config.json"),
            serde_json::to_vec_pretty(&config)?,
        )?;
    }
    match network {
        Some(network) => replace(machine.network(), serde_json::to_vec(&network)?),
        None => Ok(()),
    }
}

pub(super) fn status(machine: &Machine, args: &[String]) -> io::Result<()> {
    if let Some(arg) = args.iter().find(|a| *a != "--json") {
        return Err(other(format!("unknown option {arg}")));
    }
    let state = machine
        .state()
        .ok_or_else(|| other(format!("no machine {}", machine.name)))?;
    if args.iter().any(|a| a == "--json") {
        let status = listing::Status {
            name: machine.name.clone(),
            state,
        };
        println!(
            "{}",
            serde_json::to_string(&status).map_err(io::Error::other)?
        );
    } else {
        println!("{state}");
    }
    Ok(())
}

/// `exec NAME`: a command in the machine. -i is taken and ignored, stdin being always
/// passed on.
pub(super) fn exec(machine: &Machine, rest: Vec<String>) -> ExitCode {
    // Its creator's user and directory, unless the command says.
    let options = &rest[..rest.iter().position(|a| a == "--").unwrap_or(rest.len())];
    let given = |flag: &str| options.iter().any(|a| a == flag);
    let mut args = Vec::new();
    if let Ok(config) = machine.config() {
        if let Some(user) = config.user.filter(|_| !given("-u")) {
            args.extend(["-u".to_string(), user]);
        }
        if let Some(dir) = config.workdir.filter(|_| !given("-w")) {
            args.extend(["-w".to_string(), dir]);
        }
    }
    args.extend(rest);
    exec_as_given(machine, args)
}

/// `exec --socket` on the machine's socket, if it's running.
fn exec_as_given(machine: &Machine, args: Vec<String>) -> ExitCode {
    if machine.state().is_none() {
        eprintln!("bottle-vm: no machine {}", machine.name);
        return ExitCode::from(FAILED);
    }
    if !machine.running() {
        eprintln!("bottle-vm: {} isn't running", machine.name);
        return ExitCode::from(FAILED);
    }
    let socket = machine.socket().to_string_lossy().into_owned();
    crate::exec::main(std::iter::once(socket).chain(args))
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

/// `info --json`.
pub fn info(args: impl Iterator<Item = String>) -> ExitCode {
    if args.collect::<Vec<_>>() != ["--json"] {
        return crate::usage_error(USAGE);
    }
    println!("{}", serde_json::to_string(&info_of()).unwrap());
    ExitCode::SUCCESS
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
