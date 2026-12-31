//! `boot`: boots a bottle's VM on libkrun, in this process, until the VM ends; the
//! guest's console is this process's output.
//!
//!     bottle-runner boot SOCKET UPPER [DISK]... [--cpus N] [--mem MIB]
//!                     [--hostname NAME] [--console FILE] [--env NAME=VALUE]...
//!                     [--mount SOURCE:TARGET]... [--mounted FILE:TARGET]...
//!                     [--network FILE | --net-direct] [--ca NAME] [--nested]
//!
//! DISKs are the disks under the bottle's own, bottom first; UPPER is its
//! own, read-write. SOCKET is where the agent is
//! reached, for what's run in it. Everything run in it gets --env's variables; each --mount is a
//! host directory, read-only at TARGET (virtio-fs); each --mounted a disk, read-write, which
//! the agent mounts at TARGET, with `discard`, so what's deleted in it is given back here. With --network, the bottle has a network,
//! every connection it makes decided by FILE's policy (see bottle-net's policy): cached
//! hosts answered here and routed ones given to their services, their TLS with NAME's caching CA
//! (see bottle-net's ca), NAME being who a service is told they're from; its certificate
//! is given to the bottle at /run/bottle/ca.crt (CA_CERTIFICATE), for its image to trust. With --net-direct,
//! every connection's allowed; without either, there's none.
//! With --nested, it can run VMs of its own (/dev/kvm), if this machine's hypervisor lets it.
//! --run's JSON array of strings is what its image runs (entrypoint and command), started once
//! it's up. While it runs, its clock is set from this machine's and its freed memory given back
//! (see upkeep).
//!
//! libkrun is linked in. The VM's first root is in memory: the mount points the agent needs, and
//! the agent itself, a Linux build of bottle-agent ($BOTTLE_GUEST_AGENT, else the one built into
//! this program, else `bottle-agent` beside it), as /init.krun, the init the kernel starts: it
//! mounts what an init does, stacks the disks and moves into them (bottle-agent init). The kernel
//! is $BOTTLE_KERNEL, else `kernel` beside this program, else libkrunfw, loaded by libkrun. On
//! macOS this program needs the hypervisor entitlement, which cargo xtask dist signs it with
//! (xtask/hypervisor.entitlements).

use std::env;
use std::fs;
use std::io;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use bottle_agent_proto::init;
use bottle_net::policy::Decide as _;

use ::krun::{
    BalloonDevice, BlockDevice, ConsoleDevice, DeviceManager as _, DiskFormat,
    FreePageReportingMode, FsDevice, FsOverlay, KernelFormat, MmioDeviceManager, Payload,
    RngDevice, TermSize, TsiFlags, VmmBuilder, VsockDevice,
};

use crate::libkrun as krun;

const USAGE: &str = "boot SOCKET UPPER [DISK]... [--cpus N] [--mem MIB] \
                         [--hostname NAME] [--console FILE] [--env NAME=VALUE]... \
                         [--mount SOURCE:TARGET]... [--mounted FILE:TARGET]... \
                         [--network FILE | --net-direct] \
                         [--ca NAME] [--run JSON] [--nested]";

/// What this exits with if the VM couldn't start.
const FAILED: u8 = 255;

/// How often a bottle's network removes what's gone unused from the HTTP cache, after once at start.
const CACHE_EXPIRY_INTERVAL: std::time::Duration = std::time::Duration::from_secs(6 * 60 * 60);

/// The vsock port the agent listens on.
const AGENT_PORT: u32 = 1024;

/// The guest's vsock address.
const GUEST_CID: u64 = 3;

/// Where init is, and what the agent runs commands with, before a command's own environment: on
/// the kernel's command line, which gives init its environment.
const INIT: &str =
    "init=/init.krun PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// libkrun's own command line (its DEFAULT_KERNEL_CMDLINE, as of 2.0.0), which it only gives a
/// kernel of libkrunfw's: one of ours is given it here. Then `swiotlb=noforce`: the kernel keeps no
/// bounce buffer, which a VM over 4 GiB on x86_64 otherwise holds 64 MiB of for as long as it runs.
/// No device of libkrun's bounces, since they read the guest's memory where it is.
const KERNEL_CMDLINE: &str = "reboot=k panic=-1 panic_print=0 nomodule console=hvc0 \
                              rootfstype=virtiofs rw quiet no-kvmapf swiotlb=noforce";

/// How the kernel file is: on arm64 an Image (libkrun's raw format); on x86_64 an ELF, which
/// libkrun loads by its segments' addresses (`cargo xtask dist` wraps libkrunfw's kernel in one).
#[cfg(target_arch = "aarch64")]
const KERNEL_FORMAT: KernelFormat = KernelFormat::Raw;
#[cfg(target_arch = "x86_64")]
const KERNEL_FORMAT: KernelFormat = KernelFormat::Elf;
/// The tag of the first root's virtio-fs device.
const ROOT_TAG: &str = "/dev/root";

/// The kernel the VM boots (see KERNEL_FORMAT): $BOTTLE_KERNEL, else `kernel` beside this program
/// (see `cargo xtask dist`). Without one, libkrun loads libkrunfw, as it would anyway, if it can
/// (a static bottle-vm can't load a library).
fn kernel() -> io::Result<Option<PathBuf>> {
    let path = match env::var_os("BOTTLE_KERNEL") {
        Some(path) => PathBuf::from(path),
        None => env::current_exe()?.with_file_name("kernel"),
    };
    Ok(path.exists().then_some(path))
}

/// The bottle's environment and mounts, for the agent, in the first root.
const CONFIG: &str = "bottle-init.json";

/// The mount points the agent needs in the first root, which is read-only.
/// Where a machine's caching CA's certificate is in it, as it boots: the image's to trust (the base
/// feature's entrypoint puts it in its trust store), on /run's tmpfs, so on no disk. None for a
/// machine whose policy terminates no TLS.
const CA_CERTIFICATE: &str = "/run/bottle/ca.crt";

const MOUNT_POINTS: [&str; 4] = ["dev", "proc", "sys", "run"];

#[derive(Debug, PartialEq, Eq)]
struct Args {
    socket: PathBuf,
    upper: PathBuf,
    disks: Vec<PathBuf>,
    cpus: u8,
    mem_mib: u32,
    hostname: Option<String>,
    console: Option<PathBuf>,
    env: Vec<(String, String)>,
    /// Host directories, in the bottle at their targets: read-only, unless writable.
    mounts: Vec<(PathBuf, String, bool)>,
    /// Disks mounted in it, each at its target, read-write.
    mounted: Vec<(PathBuf, String)>,
    net: Net,
    /// Whose caching CA a cached or routed host's TLS is answered with, and who a service is told
    /// its connections are from.
    ca: Option<String>,
    /// What the image runs, started once the bottle's up.
    run: Option<Vec<String>>,
    /// Whether it can run VMs of its own.
    nested: bool,
}

/// The bottle's network: every connection decided by a policy in a file, every connection allowed
/// (for trying a machine out), or none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Net {
    Policy(PathBuf),
    Direct,
    None,
}

impl Net {
    /// The network options of `boot`, taken from `arg` and what
    /// follows it, if they're one: Some(Ok(())) if taken.
    pub fn take(
        &mut self,
        arg: &str,
        mut next: impl FnMut() -> Option<String>,
    ) -> Option<Result<(), String>> {
        match arg {
            "--network" => Some(
                next()
                    .ok_or("--network needs FILE".to_string())
                    .map(|path| *self = Net::Policy(path.into())),
            ),
            "--net-direct" => {
                *self = Net::Direct;
                Some(Ok(()))
            }
            _ => None,
        }
    }

    /// As options again, for a `boot` to come.
    pub fn args(&self) -> Vec<String> {
        match self {
            Net::Policy(path) => vec!["--network".into(), path.display().to_string()],
            Net::Direct => vec!["--net-direct".into()],
            Net::None => Vec::new(),
        }
    }
}

fn number<T: std::str::FromStr>(flag: &str, v: String) -> Result<T, String> {
    v.parse().map_err(|_| format!("{flag} {v}: not a number"))
}

fn parse(args: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut positional = Vec::new();
    let (mut cpus, mut mem_mib) = (2, 2048);
    let (mut hostname, mut console) = (None, None);
    let (mut env, mut mounts, mut mounted) = (Vec::new(), Vec::new(), Vec::new());
    let mut net = Net::None;
    let mut ca = None;
    let mut run = None;
    let mut nested = false;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        if let Some(taken) = net.take(&arg, || args.next()) {
            taken?;
            continue;
        }
        let mut value = |flag: &str| args.next().ok_or(format!("{flag} needs a value"));
        match arg.as_str() {
            "--cpus" => cpus = number("--cpus", value("--cpus")?)?,
            "--mem" => mem_mib = number("--mem", value("--mem")?)?,
            "--hostname" => hostname = Some(value("--hostname")?),
            "--console" => console = Some(value("--console")?.into()),
            "--ca" => ca = Some(value("--ca")?),
            "--nested" => nested = true,
            "--env" => {
                let pair = value("--env")?;
                let (name, val) = pair
                    .split_once('=')
                    .ok_or(format!("--env {pair}: not NAME=VALUE"))?;
                env.push((name.into(), val.into()));
            }
            "--run" => {
                let json = value("--run")?;
                let argv: Vec<String> = serde_json::from_str(&json)
                    .map_err(|_| format!("--run {json}: not a JSON array of strings"))?;
                run = Some(argv);
            }
            "--mount" => {
                let given = value("--mount")?;
                let (pair, writable) = match given.strip_suffix(":rw") {
                    Some(pair) => (pair, true),
                    None => (given.as_str(), false),
                };
                let (source, target) = pair
                    .rsplit_once(':')
                    .ok_or(format!("--mount {given}: not SOURCE:TARGET[:rw]"))?;
                mounts.push((source.into(), target.into(), writable));
            }
            "--mounted" => {
                let given = value("--mounted")?;
                let (source, target) = given
                    .rsplit_once(':')
                    .ok_or(format!("--mounted {given}: not FILE:TARGET"))?;
                mounted.push((source.into(), target.into()));
            }
            flag if flag.starts_with("--") => return Err(format!("unknown option {flag}")),
            _ => positional.push(PathBuf::from(arg)),
        }
    }
    let mut positional = positional.into_iter();
    let socket = positional.next().ok_or("no SOCKET")?;
    let upper = positional.next().ok_or("no UPPER")?;
    Ok(Args {
        socket,
        upper,
        disks: positional.collect(),
        cpus,
        mem_mib,
        hostname,
        console,
        env,
        mounts,
        mounted,
        net,
        ca,
        run,
        nested,
    })
}

/// Runs `boot` with `args`, those after `boot`. Returns only if the VM couldn't start:
/// once it has, its end is this process's, with the guest's exit status.
pub fn main(args: impl Iterator<Item = String>) -> ExitCode {
    let args = match parse(args) {
        Ok(args) => args,
        Err(e) => {
            eprintln!("bottle-vm: {e}\nusage: bottle-vm {USAGE}");
            return ExitCode::from(FAILED);
        }
    };
    let Err(e) = boot(&args);
    eprintln!("bottle-vm: {e}");
    ExitCode::from(FAILED)
}

/// The devices boot gives every VM besides those below: a balloon, an rng and a console, which
/// libkrun 1 gave every VM of its own.
const KRUN_DEVICES: usize = 3;

/// Refused if a VM with `mounts` and `disks` under its own has more devices than libkrun has
/// interrupt lines for: each virtio device has one of its own, from IRQ_BASE to IRQ_MAX, and
/// libkrun fails to start a VM it has run out for. On x86_64 that's 19 (5 to 23, of the IOAPIC's
/// 24); on arm64, 128. bottle reads how many fewer from what this says (bottles/create.rs).
pub fn room_for(mounts: usize, disks: usize) -> io::Result<()> {
    // Ours, as boot adds them: the vsock, the root, each mount, each disk under the machine's own, and that.
    let devices = KRUN_DEVICES + 1 + 1 + mounts + disks + 1;
    let lines = (krun_arch::IRQ_MAX - krun_arch::IRQ_BASE + 1) as usize;
    if mounts + disks > room() {
        return Err(io::Error::other(format!(
            "{mounts} mount(s) and {disks} disk(s) make {devices} devices, and a VM here has room \
             for {lines}: {} fewer mounts or disks",
            devices - lines
        )));
    }
    Ok(())
}

/// How many mounts and disks a machine here has room for: those room_for counts, the disks under its
/// own and its own among them (vm info says it, for bottle to plan by).
pub fn room() -> usize {
    let lines = (krun_arch::IRQ_MAX - krun_arch::IRQ_BASE + 1) as usize;
    lines - (KRUN_DEVICES + 1 + 1 + 1)
}

/// The directory a read-only mount of `source` is of: it, or if it's gone since the machine was made,
/// an empty one beside the machine's disk, `upper`. What's on the disk is still the machine's, and
/// refusing to boot would keep it from being got at.
fn source_of(source: &Path, upper: &Path) -> io::Result<PathBuf> {
    match fs::canonicalize(source) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            eprintln!("{} isn't there: mounted empty", source.display());
            let empty = upper.with_file_name("missing");
            fs::create_dir_all(&empty)?;
            Ok(empty)
        }
        found => found.map_err(|e| io::Error::other(format!("{}: {e}", source.display()))),
    }
}

fn boot(args: &Args) -> io::Result<std::convert::Infallible> {
    room_for(args.mounts.len(), args.disks.len() + args.mounted.len())?;
    let agent = guest_agent()?;
    let kernel = kernel()?;

    let path = |p: &Path| -> io::Result<PathBuf> {
        fs::canonicalize(p).map_err(|e| io::Error::other(format!("{}: {e}", p.display())))
    };
    let _ = fs::remove_file(&args.socket);
    let disks = args
        .disks
        .iter()
        .map(|d| path(d))
        .collect::<io::Result<Vec<_>>>()?;
    let upper = path(&args.upper)?;
    let mut init = vec!["init".to_string()];
    for i in 0..disks.len() {
        init.extend(["--lower".into(), format!("s{i}")]);
    }
    init.extend(["--upper".into(), "rw".into()]);
    if let Some(name) = &args.hostname {
        init.extend(["--hostname".into(), name.clone()]);
    }
    // The bottle's network: served here, on a unix socket libkrun carries the agent's vsock
    // connections to (see bottle-net's net).
    let net_socket = match &args.net {
        Net::None => None,
        net => {
            let network = match net {
                Net::Policy(path) => Some(bottle_net::Network::new(policy(path)?, args.ca.clone())),
                _ => None,
            };
            let path = net_socket_beside(&args.socket);
            let _ = fs::remove_file(&path);
            let listener = std::os::unix::net::UnixListener::bind(&path)
                .map_err(|e| io::Error::other(format!("{}: {e}", path.display())))?;
            std::thread::spawn(move || bottle_net::serve(listener, network));
            if matches!(net, Net::Policy(_)) {
                // The cache it answers from loses what's gone unused, now and every few hours.
                std::thread::spawn(|| {
                    loop {
                        bottle_net::store::Store::at_home().expire();
                        std::thread::sleep(CACHE_EXPIRY_INTERVAL);
                    }
                });
            }
            Some(path)
        }
    };
    // The bottle's network takes several descriptors here per connection it makes, and libkrun's
    // half of each fails, or worse, at the limit: macOS gives a process a shell starts 256.
    bottle_net::raise_open_files();
    // Its clock and memory kept, by exec, once the agent answers (see upkeep).
    crate::upkeep::spawn(args.socket.clone());
    // The bottle's environment, mounts and network, as a file in the first root (see
    // bottle-agent init).
    let mut config = init::Config {
        env: args.env.clone(),
        mounts: args
            .mounts
            .iter()
            .enumerate()
            .map(|(i, (_, target, writable))| init::Mount {
                source: format!("m{i}"),
                target: target.clone(),
                writable: *writable,
            })
            .collect(),
        net: net_socket.as_ref().map(|_| init::Net {
            address: ADDRESS.into(),
            host: "vsock".into(),
        }),
        run: args.run.clone(),
        files: vec![],
        mounted: (0..args.mounted.len())
            .map(|i| init::MountedDisk {
                source: format!("v{i}"),
                target: args.mounted[i].1.clone(),
            })
            .collect(),
    };
    // Its caching CA's certificate, where the image trusts it from as it starts (CA_CERTIFICATE).
    if let (Net::Policy(path), Some(name)) = (&args.net, &args.ca)
        && let Some(pem) = bottle_net::ca::certificate(name, &policy(path)?.terminated_hosts())?
    {
        config.files.push(init::File {
            path: CA_CERTIFICATE.into(),
            content: pem,
        });
    }
    let config = leak(serde_json::to_vec(&config).expect("a config is JSON"));
    init.extend(["--config".into(), format!("/{CONFIG}")]);
    init.extend(["--vsock".into(), AGENT_PORT.to_string()]);
    let init = leak(serde_json::to_vec(&init).expect("arguments are JSON"));
    let mounts = args
        .mounts
        .iter()
        .enumerate()
        .map(|(i, (source, _, writable))| {
            let source = match writable {
                true => path(source)?,
                false => source_of(source, &upper)?,
            };
            Ok((format!("m{i}"), source, *writable))
        })
        .collect::<io::Result<Vec<_>>>()?;
    // Open as long as the VM runs, which is as long as this process does.
    let console: Option<&'static fs::File> = match &args.console {
        Some(p) => {
            Some(Box::leak(Box::new(fs::File::create(p).map_err(|e| {
                io::Error::other(format!("{}: {e}", p.display()))
            })?)))
        }
        None => None,
    };

    let level = env::var("BOTTLE_KRUN_LOG")
        .ok()
        .and_then(|l| l.parse().ok())
        .unwrap_or(1);
    krun::set_log_level(level);
    let mut devices = MmioDeviceManager::new();
    // Memory the guest frees goes back to the host, really, on macOS too.
    let mut balloon = BalloonDevice::new().map_err(krun::error("adding the balloon"))?;
    balloon.set_free_page_reporting_mode(FreePageReportingMode::Replace);
    devices.add(balloon);
    devices.add(RngDevice::new().map_err(krun::error("adding the rng"))?);
    // The guest's console: the file, else this process's stdio, as libkrun 1 had it.
    let mut ports = ConsoleDevice::builder();
    match console {
        Some(file) => ports.add_inout_port(
            "",
            None,
            Some(file.as_fd()),
            Some(&TermSize { cols: 0, rows: 0 }),
        ),
        None => {
            let [stdin, stdout, stderr] = krun::stdio();
            ports.add_default_console(Some(stdin), Some(stdout), Some(stderr))
        }
    }
    .map_err(krun::error("adding the console"))?;
    devices.add(ports.build().map_err(krun::error("adding the console"))?);
    // vsock for the agent alone: no TSI, which would give the guest sockets of the host's.
    let mut vsock =
        VsockDevice::new(GUEST_CID, TsiFlags::empty()).map_err(krun::error("adding vsock"))?;
    vsock.add_unix_port(AGENT_PORT, &args.socket, true);
    if let Some(net_socket) = &net_socket {
        // The guest connects; libkrun connects here for it.
        vsock.add_unix_port(bottle_net::PORT, net_socket, false);
    }
    devices.add(vsock);
    // The first root: no host directory, only what's added to it.
    let mut overlay = FsOverlay::new();
    for dir in MOUNT_POINTS {
        overlay
            .add_dir(dir.as_bytes(), 0o040755)
            .map_err(krun::error(&format!("adding /{dir}")))?;
    }
    overlay
        .add_file(b"init.krun", agent, 0o100755, false)
        .map_err(krun::error("adding the agent"))?;
    overlay
        .add_file(CONFIG.as_bytes(), config, 0o100644, false)
        .map_err(krun::error("adding the bottle's config"))?;
    overlay
        .add_file(init::ARGS.as_bytes(), init, 0o100644, false)
        .map_err(krun::error("adding init's arguments"))?;
    let mut root = FsDevice::new_null(ROOT_TAG).map_err(krun::error("adding the root"))?;
    root.set_overlay(overlay);
    devices.add(root);
    for (tag, source, writable) in &mounts {
        let mount = if *writable {
            FsDevice::new(tag, source)
        } else {
            FsDevice::new_read_only(tag, source)
        };
        devices.add(mount.map_err(krun::error("adding a mount"))?);
    }
    for (i, disk) in disks.iter().enumerate() {
        let mut lower = BlockDevice::new(&format!("s{i}"), disk, DiskFormat::Raw)
            .map_err(krun::error("adding a disk"))?;
        lower.set_read_only(true);
        devices.add(lower);
    }
    devices.add(
        BlockDevice::new("rw", &upper, DiskFormat::Raw)
            .map_err(krun::error("adding the bottle's disk"))?,
    );
    for (i, (disk, _)) in args.mounted.iter().enumerate() {
        devices.add(
            BlockDevice::new(&format!("v{i}"), &path(disk)?, DiskFormat::Raw)
                .map_err(krun::error("adding a mounted disk"))?,
        );
    }
    let payload = match kernel {
        Some(kernel) => Payload::load_external(&kernel, KERNEL_FORMAT, None, &cmdline())
            .map_err(krun::error("loading the kernel"))?,
        None => {
            let mut payload = Payload::load_krunfw().map_err(krun::error("loading libkrunfw"))?;
            payload.append_cmdline(INIT);
            payload
        }
    };
    let mut vm = VmmBuilder::new();
    // No more than the hypervisor gives a VM (HVF's own limit on a Mac; KVM's on Linux).
    let cpus = match krun::max_vcpus() {
        Some(most) if args.cpus > most => most,
        _ => args.cpus,
    };
    vm.vcpus(cpus).map_err(krun::error("setting cpus"))?;
    vm.ram_mib(args.mem_mib)
        .map_err(krun::error("setting memory"))?;
    if args.nested && !::krun::check_nested_virt() {
        return Err(io::Error::other(
            "this machine's hypervisor doesn't let a VM run VMs of its own (nested virtualization)",
        ));
    }
    vm.nested_virt(args.nested);
    // Its memory 2 MiB at a time, not 4 KiB: each piece the VM first touches is an exit to here, and
    // for a VM in a VM, several more of that one's. What it gives back is in 2 MiB blocks too (see
    // upkeep.rs). A kernel without them refuses the advice.
    if Path::new("/sys/kernel/mm/transparent_hugepage").exists() {
        vm.transparent_huge_pages(true)
            .map_err(krun::error("asking for huge pages"))?;
    }
    vm.payload(payload).devices(devices);
    let vm = vm.build().map_err(krun::error("making the VM"))?;
    match vm.run_and_exit() {
        Err(e) => Err(krun::error("starting the VM")(e)),
    }
}

/// `bytes`, kept for as long as the VM runs, which is as long as this process does.
fn leak(bytes: Vec<u8>) -> &'static [u8] {
    Box::leak(bytes.into_boxed_slice())
}

/// The kernel's command line: libkrun's own, then where init is and its environment. Its
/// arguments are in the first root (see bottle_agent_proto::init::ARGS).
fn cmdline() -> String {
    format!("{KERNEL_CMDLINE} {INIT}")
}

/// The bottle's address, on an interface of its own with nothing behind it: what leaves it is the
/// agent's to carry (see bottle-agent's net). smolvm's, as the bottle had it.
const ADDRESS: &str = "100.96.0.2/30";

/// The unix socket the bottle's network is served on: beside the agent's, unless that makes too
/// long a path for one (104 bytes, on macOS).
fn net_socket_beside(socket: &Path) -> PathBuf {
    let mut beside = socket.as_os_str().to_owned();
    beside.push(".net");
    if beside.len() < 100 {
        return beside.into();
    }
    env::temp_dir().join(format!("bottle-net-{}.sock", std::process::id()))
}

/// A machine's network policy, as a file has it (see bottle-net's policy).
pub fn policy(path: &Path) -> io::Result<bottle_net::policy::Policy> {
    let json = fs::read(path).map_err(|e| io::Error::other(format!("{}: {e}", path.display())))?;
    serde_json::from_slice(&json).map_err(|e| io::Error::other(format!("{}: {e}", path.display())))
}

/// The agent bottle-vm was built with, if it was (see build.rs).
#[cfg(embedded_agent)]
const EMBEDDED_AGENT: Option<&[u8]> = Some(include_bytes!(concat!(env!("OUT_DIR"), "/agent")));
#[cfg(not(embedded_agent))]
const EMBEDDED_AGENT: Option<&[u8]> = None;

/// The agent the VM runs: $BOTTLE_GUEST_AGENT, else the one bottle-vm was built with, else
/// `bottle-agent` beside this program. libkrun serves it from this memory for as long as the VM
/// runs, which is as long as this process does.
fn guest_agent() -> io::Result<&'static [u8]> {
    let path = match env::var_os("BOTTLE_GUEST_AGENT") {
        Some(path) => PathBuf::from(path),
        None => {
            if let Some(agent) = EMBEDDED_AGENT {
                return Ok(agent);
            }
            let beside = env::current_exe()?.with_file_name("bottle-agent");
            if !beside.exists() {
                return Err(io::Error::other(format!(
                    "no agent for the VM: none built in, none at {}, and no $BOTTLE_GUEST_AGENT",
                    beside.display()
                )));
            }
            beside
        }
    };
    let agent =
        fs::read(&path).map_err(|e| io::Error::other(format!("{}: {e}", path.display())))?;
    Ok(Box::leak(agent.into_boxed_slice()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(line: &str) -> Result<Args, String> {
        parse(line.split(' ').map(String::from))
    }

    #[test]
    fn a_vm_has_room_for_as_many_devices_as_libkrun_has_lines() {
        let lines = (krun_arch::IRQ_MAX - krun_arch::IRQ_BASE + 1) as usize;
        // Six of its own, and three disks (an image of bottle's), leave the rest for mounts.
        let mounts = lines - 6 - 3;
        assert!(room_for(mounts, 3).is_ok());
        let refused = room_for(mounts + 1, 3).unwrap_err().to_string();
        assert!(
            refused.contains(&format!("room for {lines}: 1 fewer mounts or disks")),
            "{refused}"
        );
        if cfg!(target_arch = "x86_64") {
            assert_eq!(lines, 19);
        }
    }

    #[test]
    fn a_mount_thats_gone_is_an_empty_one() {
        let dir = std::env::temp_dir().join(format!("bottle-boot-{}", std::process::id()));
        let there = dir.join("there");
        fs::create_dir_all(&there).unwrap();
        let upper = dir.join("disk");
        assert_eq!(
            source_of(&there, &upper).unwrap(),
            fs::canonicalize(&there).unwrap()
        );
        let empty = source_of(&dir.join("gone"), &upper).unwrap();
        assert_eq!(empty, dir.join("missing"));
        assert_eq!(fs::read_dir(&empty).unwrap().count(), 0);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn parses_positionals_and_options_in_any_order() {
        let a = args("/s --cpus 4 /rw /d0 --mem 4096 /d1 --hostname b --env A=b=c --mount /h/x:/x")
            .unwrap();
        assert_eq!(a.env, [("A".to_string(), "b=c".to_string())]);
        assert_eq!(a.mounts, [(PathBuf::from("/h/x"), "/x".to_string(), false)]);
        assert_eq!(a.socket, PathBuf::from("/s"));
        assert_eq!(a.upper, PathBuf::from("/rw"));
        assert_eq!(a.disks, [PathBuf::from("/d0"), PathBuf::from("/d1")]);
        assert_eq!((a.cpus, a.mem_mib), (4, 4096));
        assert_eq!(a.hostname.as_deref(), Some("b"));
        assert_eq!(a.console, None);
        assert!(!a.nested);
        assert!(args("/s --nested /rw").unwrap().nested);
    }

    #[test]
    fn the_network_is_a_policy_direct_or_none() {
        assert_eq!(args("/s /rw").unwrap().net, Net::None);
        assert_eq!(args("/s /rw --net-direct").unwrap().net, Net::Direct);
        let a = args("/s --network /m/network.json /rw").unwrap();
        assert_eq!(a.net, Net::Policy("/m/network.json".into()));
        assert_eq!(a.net.args(), ["--network", "/m/network.json"]);
        assert_eq!(a.ca, None);
        let a = args("/s --network /m/network.json --ca m1 /rw").unwrap();
        assert_eq!(a.ca.as_deref(), Some("m1"));
        assert_eq!(
            args("/s /rw --network").unwrap_err(),
            "--network needs FILE"
        );
    }

    #[test]
    fn refuses_what_it_cant_boot() {
        assert_eq!(args("/s").unwrap_err(), "no UPPER");
        assert_eq!(
            args("/s /rw --cpus x").unwrap_err(),
            "--cpus x: not a number"
        );
        assert_eq!(
            args("/s /rw --cpus 300").unwrap_err(),
            "--cpus 300: not a number"
        );
        assert_eq!(args("/s /rw --nope").unwrap_err(), "unknown option --nope");
    }
}
