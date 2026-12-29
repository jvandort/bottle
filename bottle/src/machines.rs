//! Bottles as bottle-runner's machines: every `bottle-runner` invocation bottle makes, but serve's.
//!
//! bottle-runner runs each machine as a libkrun VM of its own, booting the image's disks stacked
//! by overlayfs, with bottle's agent as its init. bottle relies on, and tests/test_krun_contract.py
//! checks: decided egress (a machine decides each TCP connection by the policy it was made with,
//! caching what it says, and gives what it routes to bottle serve's sockets; it has no UDP); DNS,
//! answered in the guest from the runner's resolver at the time of each lookup; exec, its stdin,
//! stdout and stderr streamed, and exit status kept; read-only mounts, the image's environment and
//! -e reaching every exec, and a disk kept across stops.
//!
//! Each function takes the bottle-runner it runs (`Cli`): this machine's, or a runner's (reached over
//! ssh, runner::command), a machine named as that bottle-runner names it. This machine's is
//! $BOTTLE_RUNNER's, else `bottle-runner` on PATH. Which it is, is Cli's alone: what's asked of
//! either is the same.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use bottle_formats::image::Build;
use bottle_formats::listing::{self, State};
use bottle_formats::policy::Policy;

/// The runner that's this machine, as a runner's name.
pub const LOCAL: &str = "local";

/// Where bottle-runner runs: on this machine, or a runner's (reached over ssh).
#[derive(Debug, Clone, PartialEq)]
pub enum Cli {
    Local,
    Runner {
        name: String,
        /// Seconds; None: the usual.
        connect_timeout: Option<u32>,
    },
}

/// bottle-runner here: $BOTTLE_RUNNER's, else the one beside this program (a distribution's), else the
/// one on PATH.
pub fn binary() -> String {
    if let Some(given) = std::env::var("BOTTLE_RUNNER")
        .ok()
        .filter(|b| !b.is_empty())
    {
        return given;
    }
    std::env::current_exe()
        .ok()
        .map(|me| me.with_file_name("bottle-runner"))
        .filter(|beside| beside.is_file())
        .map_or_else(
            || "bottle-runner".into(),
            |beside| beside.display().to_string(),
        )
}

/// `bottle vm [--runner RUNNER] ARGS...`: bottle-runner with `args`, as if run there yourself, its
/// output, exit status and terminal this process's. Here unless a runner's named (`local` is here).
/// `bottle disk [--runner RUNNER] ARGS...` is the same, `command` (`disk`) first.
pub fn passthrough(command: Option<&str>, mut args: Vec<String>) -> std::process::ExitCode {
    let mut runner = None;
    if args.first().is_some_and(|a| a == "--runner") {
        let Some(named) = args.get(1).cloned() else {
            return crate::usage_error(&format!(
                "{} [--runner RUNNER] ARGS...",
                command.unwrap_or("vm")
            ));
        };
        args.drain(..2);
        runner = Some(named).filter(|r| r != LOCAL);
    }
    if let Some(command) = command {
        args.insert(0, command.to_string());
    }
    match runner {
        Some(runner) => crate::runner::passthrough(&runner, &args),
        None => exec_here(args),
    }
}

/// bottle-runner here, run with `args` in this process's place, so its terminal, signals and exit
/// status are its own.
fn exec_here(args: Vec<String>) -> std::process::ExitCode {
    use std::os::unix::process::CommandExt;
    let binary = binary();
    let error = std::process::Command::new(&binary).args(args).exec();
    eprintln!("bottle: error: {binary}: {error}");
    std::process::ExitCode::from(crate::FAILED)
}

/// This program, as a command line names it: $BOTTLE_CLI, if it's set, else the one running.
pub fn me() -> String {
    if let Some(given) = std::env::var("BOTTLE_CLI").ok().filter(|c| !c.is_empty()) {
        return given;
    }
    std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "bottle".into())
}

/// A failure bottle-runner said: no such machine, or anything else.
#[derive(Debug)]
pub enum Error {
    Missing(String),
    Failed(String),
}

impl From<Error> for String {
    fn from(e: Error) -> String {
        match e {
            Error::Missing(m) | Error::Failed(m) => m,
        }
    }
}

impl Cli {
    pub fn runner(name: &str) -> Cli {
        Cli::Runner {
            name: name.into(),
            connect_timeout: None,
        }
    }

    /// bottle-runner with `args` there, ready to run, with no terminal.
    pub fn command(&self, args: &[String]) -> Result<Command, String> {
        self.command_with(args, false)
    }

    /// bottle-runner with `args` there, ready to run: with a terminal there if `tty`, for a
    /// runner's (this machine's has whatever this process has).
    pub fn command_with(&self, args: &[String], tty: bool) -> Result<Command, String> {
        match self {
            Cli::Local => {
                let mut command = Command::new(binary());
                command.args(args);
                Ok(command)
            }
            Cli::Runner {
                name,
                connect_timeout,
            } => {
                crate::runner::command(name, *connect_timeout, args, tty).map_err(|e| e.to_string())
            }
        }
    }

    /// Refused as unreachable if what ran there (as `command` made it) exited `code` because ssh
    /// couldn't get there, having said `stderr`.
    pub fn reached(&self, code: Option<i32>, stderr: &[u8]) -> Result<(), String> {
        match self {
            Cli::Local => Ok(()),
            Cli::Runner { name, .. } => {
                crate::runner::reached(name, code, &String::from_utf8_lossy(stderr))
                    .map_err(|e| e.to_string())
            }
        }
    }

    /// What's said when the program this runs isn't there.
    pub fn missing(&self) -> String {
        match self {
            Cli::Local => format!(
                "no bottle-runner at {}: install it, or set BOTTLE_RUNNER (bin/bottle does, from a checkout)",
                binary()
            ),
            Cli::Runner { .. } => "no ssh here: install it, or set BOTTLE_SSH".into(),
        }
    }

    /// bottle-runner with `args` there, its output read, `input` its stdin (else nothing). Refused
    /// if the runner's unreachable.
    pub fn run(&self, args: &[String], input: Option<&[u8]>) -> Result<Output, String> {
        let mut cli = self.command(args)?;
        crate::interrupt::guard(&mut cli)?;
        let line = crate::timing::line(argv(&cli).iter().map(std::ffi::OsStr::new));
        let mut child = cli
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|_| self.missing())?;
        let mut stdin = child.stdin.take().unwrap();
        let input = input.unwrap_or_default().to_vec();
        // Written beside the reading, so a big input never waits on output nobody reads.
        let writer = std::thread::spawn(move || {
            let _ = stdin.write_all(&input);
        });
        let output = crate::timing::timed(|| line, || child.wait_with_output())
            .map_err(|e| e.to_string())?;
        let _ = writer.join();
        self.reached(output.status.code(), &output.stderr)?;
        Ok(output)
    }
}

/// `command`'s command line: its program, then its arguments (for a process of another's to run, or
/// to say what ran).
pub fn argv(command: &Command) -> Vec<String> {
    std::iter::once(command.get_program())
        .chain(command.get_args())
        .map(|a| a.to_string_lossy().into_owned())
        .collect()
}

pub use crate::runner::SAYS;

/// bottle-runner's or this program's last message on stderr ("bottle-runner: ...", "bottle: error:
/// ..."), to its end, else stderr as it is. A message can be of many lines: a machine that didn't
/// start is said with the ends of its logs, which say why.
pub fn error_of(stderr: &str) -> String {
    let stderr = stderr.trim();
    let starts = std::iter::once(0).chain(stderr.match_indices('\n').map(|(at, _)| at + 1));
    let mut messages = starts.filter_map(|at| {
        let from = &stderr[at..];
        from.strip_prefix(SAYS)
            .or_else(|| from.strip_prefix("bottle: error: "))
    });
    messages.next_back().unwrap_or(stderr).to_string()
}

fn run(cli: &Cli, args: &[String], input: Option<&[u8]>) -> Result<String, Error> {
    let output = cli.run(args, input).map_err(Error::Failed)?;
    if !output.status.success() {
        crate::interrupt::check().map_err(Error::Failed)?;
        let message = error_of(&String::from_utf8_lossy(&output.stderr));
        if message.starts_with("no machine ") {
            return Err(Error::Missing(message));
        }
        return Err(Error::Failed(if message.is_empty() {
            format!(
                "bottle-runner {} failed (exit {})",
                args.iter().take(2).cloned().collect::<Vec<_>>().join(" "),
                output.status.code().unwrap_or(-1)
            )
        } else {
            message
        }));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| s.to_string()).collect()
}

/// Has bottle-runner make a disk by `build` (`args`, its `build NAME ...`), `tar` being its context,
/// and what's said of it given to `say` as it comes: the disk. Its stdin stays open till it's done:
/// closed, as it is if this process is interrupted, or dies, the build ends, and leaves nothing.
pub fn build(
    args: &[String],
    build: &Build,
    tar: &[u8],
    cli: &Cli,
    say: &mut dyn FnMut(&[u8]),
) -> Result<listing::Disk, String> {
    let mut building = cli.command(args)?;
    let command = argv(&building);
    crate::interrupt::guard(&mut building)?;
    let mut child = building
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| cli.missing())?;
    let mut stdout = child.stdout.take().unwrap();
    let made = std::thread::spawn(move || {
        let mut made = String::new();
        let _ = stdout.read_to_string(&mut made);
        made
    });
    let mut said = Vec::new();
    let line = crate::timing::line(command.iter().map(std::ffi::OsStr::new));
    let status = crate::timing::timed(
        || line,
        || {
            // If it's gone already, its stderr says why.
            let mut stdin = child.stdin.take();
            let _ = build.write(tar, stdin.as_mut().unwrap());
            let mut stderr = child.stderr.take().unwrap();
            let mut chunk = [0u8; 8192];
            loop {
                match stderr.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        say(&chunk[..n]);
                        said.extend(&chunk[..n]);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
                if crate::interrupt::check().is_err() {
                    stdin = None;
                }
            }
            drop(stdin);
            child.wait()
        },
    )
    .map_err(|e| e.to_string())?;
    let made = made.join().unwrap_or_default();
    if status.success() {
        return serde_json::from_str(&made).map_err(|e| format!("bottle-runner build: {e}"));
    }
    crate::interrupt::check()?;
    cli.reached(status.code(), &said)?;
    Err(error_of(&String::from_utf8_lossy(&said)))
}

/// Has bottle-runner pull a registry's image onto a disk (`args`, its `oci pull REF NAME ...`): the
/// disk.
pub fn pull(args: &[&str], cli: &Cli) -> Result<listing::Disk, String> {
    let made = run(cli, &strings(args), None)?;
    serde_json::from_str(&made).map_err(|e| format!("bottle-runner oci pull: {e}"))
}

/// Deletes disks `names` there, in order, stopping at the first that can't be.
pub fn remove_disks(names: &[String], cli: &Cli) -> Result<(), String> {
    let args = [&strings(&["disk", "rm"]), names].concat();
    run(cli, &args, None)?;
    Ok(())
}

/// Labels disk `name` with `set`, and takes `unset` away.
pub fn label_disk(
    name: &str,
    set: &BTreeMap<String, String>,
    unset: &[&str],
    cli: &Cli,
) -> Result<(), String> {
    let mut args = strings(&["disk", "label", name]);
    args.extend(set.iter().map(|(k, v)| format!("{k}={v}")));
    for k in unset {
        args.extend(strings(&["--unset", k]));
    }
    run(cli, &args, None)?;
    Ok(())
}

/// A repo's objects, mounted read-only at `target`.
#[derive(Debug, Clone, PartialEq)]
pub struct Mount {
    pub source: PathBuf,
    pub target: String,
}

/// An image, as a machine is made on it: its top disk, and the environment it gives (builds.rs
/// finds and builds them).
#[derive(Clone, Debug, PartialEq)]
pub struct Image {
    pub disk: String,
    pub env: BTreeMap<String, String>,
}

/// Whether `failure` is that a disk wasn't there: found, then deleted by another bottle process's
/// sweep.
pub fn is_gone(failure: &str) -> bool {
    failure.contains("no disk ")
}

/// What a machine is made with.
pub struct Create<'a> {
    pub name: &'a str,
    pub image: &'a Image,
    pub mounts: Vec<Mount>,
    pub env: BTreeMap<String, String>,
    /// MiB; None: bottle-vm's default. It has all its host's CPUs.
    pub memory_mib: Option<u64>,
    /// How big its root can grow, in GiB.
    pub root_gib: u64,
    /// Whether it can run VMs of its own.
    pub nested: bool,
    pub user: Option<&'a str>,
    pub workdir: Option<&'a str>,
    pub labels: BTreeMap<String, String>,
    /// Its disks, by name, each at its path: they're there already.
    pub disks: Vec<(String, String)>,
}

/// Create a stopped machine on `image`, its mounts read-only: its root a disk of its name, on the
/// image's top disk, sparse, where what the machine writes goes, deleted with it (`delete`). It has
/// the image's environment under its own, and runs what a bottle runs as it starts. `user` and
/// `workdir` are who and where its commands run unless they say; `labels`, what `bottle-runner vm ls`
/// shows of it; `network`, the policy every connection it makes is decided by, kept with it.
pub fn create(machine: &Create, network: &Policy, cli: &Cli) -> Result<(), String> {
    create_disk(
        machine.name,
        machine.root_gib,
        Some(&machine.image.disk),
        cli,
    )?;
    let made = create_on_root(machine, network, cli);
    if made.is_err() {
        let _ = remove_disk(machine.name, cli);
    }
    made
}

fn create_on_root(machine: &Create, network: &Policy, cli: &Cli) -> Result<(), String> {
    let root = format!("{}:/", machine.name);
    let mut args = strings(&["vm", "create", machine.name, "--disk", &root]);
    if let Some(mib) = machine.memory_mib {
        args.extend(["--mem".into(), mib.to_string()]);
    }
    if machine.nested {
        args.push("--nested".into());
    }
    if let Some(user) = machine.user {
        args.extend(["--user".into(), user.into()]);
    }
    if let Some(workdir) = machine.workdir {
        args.extend(["--workdir".into(), workdir.into()]);
    }
    for (key, value) in &machine.labels {
        args.extend(["--label".into(), format!("{key}={value}")]);
    }
    for m in &machine.mounts {
        args.extend([
            "-v".into(),
            format!("{}:{}:ro", m.source.display(), m.target),
        ]);
    }
    let mut env = machine.image.env.clone();
    env.extend(machine.env.clone());
    for (key, value) in &env {
        args.extend(["-e".into(), format!("{key}={value}")]);
    }
    for (disk, path) in &machine.disks {
        args.extend(["--disk".into(), format!("{disk}:{path}")]);
    }
    args.extend(["--network".into(), "-".into(), "--".into()]);
    args.extend(crate::images::run());
    run(cli, &args, Some(policy_json(network).as_bytes()))?;
    Ok(())
}

/// Give a stopped machine the policy its connections are decided by (one made before it had one,
/// say).
pub fn configure(machine: &str, network: &Policy, cli: &Cli) -> Result<(), String> {
    run(
        cli,
        &strings(&["vm", "configure", machine, "--network", "-"]),
        Some(policy_json(network).as_bytes()),
    )?;
    Ok(())
}

/// Give a stopped machine `memory_mib` of memory, and have it run VMs of its own, or not.
pub fn resize(machine: &str, memory_mib: u64, nested: bool, cli: &Cli) -> Result<(), String> {
    let nested = if nested { "--nested" } else { "--no-nested" };
    let mib = memory_mib.to_string();
    run(
        cli,
        &strings(&["vm", "configure", machine, "--mem", &mib, nested]),
        None,
    )?;
    Ok(())
}

fn policy_json(policy: &Policy) -> String {
    serde_json::to_string(policy).expect("a policy is JSON")
}

/// Start a machine: by the policy it was made with, nothing else needed.
pub fn start(machine: &str, cli: &Cli) -> Result<(), String> {
    run(cli, &strings(&["vm", "start", machine]), None)?;
    Ok(())
}

/// Stop a running machine, its disk kept.
pub fn stop(machine: &str, cli: &Cli) -> Result<(), String> {
    run(cli, &strings(&["vm", "stop", machine]), None)?;
    Ok(())
}

/// Delete a machine, and its root, the disk of its name, which create made for it; a no-op for
/// either that isn't there.
pub fn delete(machine: &str, cli: &Cli) -> Result<(), String> {
    if state(machine, cli)?.is_some() {
        run(cli, &strings(&["vm", "delete", machine, "-f"]), None)?;
    }
    match remove_disk(machine, cli) {
        Err(e) if is_gone(&e) => Ok(()),
        done => done,
    }
}

/// Every machine there, whoever made them, by name: its state, as state says it.
pub fn states(cli: &Cli) -> Result<BTreeMap<String, State>, String> {
    let listed = run(cli, &strings(&["vm", "ls", "--json"]), None)?;
    let machines: Vec<listing::Machine> = serde_json::from_str(if listed.trim().is_empty() {
        "[]"
    } else {
        &listed
    })
    .map_err(|e| format!("bottle-runner vm ls: {e}"))?;
    Ok(machines.into_iter().map(|m| (m.name, m.state)).collect())
}

/// Where `machine` is; None if there's no such machine.
pub fn state(machine: &str, cli: &Cli) -> Result<Option<State>, String> {
    match run(cli, &strings(&["vm", "status", machine, "--json"]), None) {
        Ok(said) => {
            let status: listing::Status =
                serde_json::from_str(&said).map_err(|e| format!("bottle-runner vm status: {e}"))?;
            Ok(Some(status.state))
        }
        Err(Error::Missing(_)) => Ok(None),
        Err(Error::Failed(m)) => Err(m),
    }
}

/// How a command runs in a machine: as whom, where, with what.
#[derive(Default)]
pub struct Exec<'a> {
    pub user: Option<&'a str>,
    pub workdir: Option<&'a str>,
    pub env: BTreeMap<String, String>,
    pub tty: bool,
    /// Not started for it, if it's stopped.
    pub if_running: bool,
}

/// bottle-runner's exec arguments.
pub fn exec_args(machine: &str, argv: &[String], how: &Exec) -> Vec<String> {
    let mut args = strings(&["vm", "exec", machine]);
    if how.if_running {
        args.push("--if-running".into());
    }
    if how.tty {
        args.push("-t".into());
    }
    if let Some(user) = how.user {
        args.extend(["-u".into(), user.into()]);
    }
    if let Some(workdir) = how.workdir {
        args.extend(["-w".into(), workdir.into()]);
    }
    for (key, value) in &how.env {
        args.extend(["-e".into(), format!("{key}={value}")]);
    }
    args.push("--".into());
    args.extend(argv.iter().cloned());
    args
}

/// Run a command in a running machine and return its output; `input` is its stdin.
pub fn exec(
    machine: &str,
    argv: &[String],
    how: &Exec,
    input: Option<&str>,
    cli: &Cli,
) -> Result<String, String> {
    Ok(run(
        cli,
        &exec_args(machine, argv, how),
        Some(input.unwrap_or_default().as_bytes()),
    )?)
}

/// What runs `argv` in a machine with stdin attached (and a terminal, if `how.tty`), for the caller
/// to run as it will.
pub fn exec_command(
    machine: &str,
    argv: &[String],
    how: &Exec,
    cli: &Cli,
) -> Result<Command, String> {
    cli.command_with(&exec_args(machine, argv, how), how.tty)
}

/// The disks there, by name.
pub fn disks(cli: &Cli) -> Result<BTreeMap<String, listing::Disk>, String> {
    let listed = run(cli, &strings(&["disk", "ls", "--json"]), None)?;
    let disks: Vec<listing::Disk> =
        serde_json::from_str(&listed).map_err(|e| format!("bottle-runner disk ls: {e}"))?;
    Ok(disks.into_iter().map(|v| (v.name.clone(), v)).collect())
}

/// Makes disk `name` there, able to grow to `gib`: empty, or what disk `parent` has under what's
/// written to it.
pub fn create_disk(name: &str, gib: u64, parent: Option<&str>, cli: &Cli) -> Result<(), String> {
    let mut args = strings(&["disk", "create", name, "--size", &gib.to_string()]);
    args.extend(parent.into_iter().flat_map(|p| strings(&["--parent", p])));
    run(cli, &args, None)?;
    Ok(())
}

/// Lets disk `name` there grow to `gib`.
pub fn grow_disk(name: &str, gib: u64, cli: &Cli) -> Result<(), String> {
    let args = strings(&["disk", "grow", name, "--size", &gib.to_string()]);
    run(cli, &args, None)?;
    Ok(())
}

/// Deletes disk `name` there, and what's on it.
pub fn remove_disk(name: &str, cli: &Cli) -> Result<(), String> {
    remove_disks(std::slice::from_ref(&name.to_string()), cli)
}

/// Copies disk `name` from `from` to `to`, through this machine: what of it has data, checked
/// whole as it's received there, where it's there only once it's all there. `from` keeps its own.
pub fn copy_disk(name: &str, from: &Cli, to: &Cli) -> Result<(), String> {
    let mut sender = from.command(&strings(&["disk", "send", name]))?;
    let mut receiver = to.command(&strings(&["disk", "receive", name]))?;
    let line = crate::timing::line(
        argv(&sender)
            .into_iter()
            .chain(argv(&receiver))
            .collect::<Vec<_>>()
            .iter()
            .map(std::ffi::OsStr::new),
    );
    crate::interrupt::guard(&mut sender)?;
    let mut sender = sender
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| from.missing())?;
    let stream = sender.stdout.take().unwrap();
    crate::interrupt::guard(&mut receiver)?;
    let receiver = receiver
        .stdin(Stdio::from(stream))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let receiver = match receiver {
        Ok(receiver) => receiver,
        Err(_) => {
            let _ = sender.kill();
            let _ = sender.wait();
            return Err(to.missing());
        }
    };
    let received =
        crate::timing::timed(|| line, || receiver.wait_with_output()).map_err(|e| e.to_string())?;
    let sent = sender.wait_with_output().map_err(|e| e.to_string())?;
    crate::interrupt::check()?;
    from.reached(sent.status.code(), &sent.stderr)?;
    to.reached(received.status.code(), &received.stderr)?;
    // The sender's failure is why, if it failed: the receiver then only saw its stream end.
    if !sent.status.success() {
        return Err(error_of(&String::from_utf8_lossy(&sent.stderr)));
    }
    if !received.status.success() {
        return Err(error_of(&String::from_utf8_lossy(&received.stderr)));
    }
    Ok(())
}

/// The machine's memory (memory_mib) and cores (cpus), as bottle-runner there sees them.
pub fn info(cli: &Cli) -> Result<listing::Info, String> {
    let said = run(cli, &strings(&["vm", "info", "--json"]), None)?;
    serde_json::from_str(&said).map_err(|e| format!("bottle-runner info: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tempdir;

    #[test]
    fn the_binary_is_bottle_runner_unless_named() {
        let env = tempdir::isolated();
        tempdir::set(&env, "BOTTLE_RUNNER", "");
        assert_eq!(binary(), "bottle-runner");
        tempdir::set(&env, "BOTTLE_RUNNER", "/opt/bottle-runner");
        assert_eq!(binary(), "/opt/bottle-runner");
        assert_eq!(
            argv(&Cli::Local.command(&strings(&["vm", "ls"])).unwrap()),
            ["/opt/bottle-runner", "vm", "ls"]
        );
    }

    #[test]
    fn an_exec_as_bottle_runner_takes_it() {
        let how = Exec {
            user: Some("genie"),
            workdir: Some("/workspace"),
            env: BTreeMap::from([("A".into(), "1".into())]),
            tty: true,
            if_running: true,
        };
        assert_eq!(
            exec_args("m", &["git".into(), "push".into()], &how),
            [
                "vm",
                "exec",
                "m",
                "--if-running",
                "-t",
                "-u",
                "genie",
                "-w",
                "/workspace",
                "-e",
                "A=1",
                "--",
                "git",
                "push"
            ]
        );
    }

    #[test]
    fn its_message_is_the_last_it_said_to_its_end() {
        assert_eq!(
            error_of("warming up\nbottle-runner: one\nbottle-runner: no machine m\n"),
            "no machine m"
        );
        // Its machine's log is part of what it says, not a message of its own.
        let failed = "starting m: the VM ended\nboot.log:\nbottle-vm: /dev/kvm: Permission denied";
        assert_eq!(error_of(&format!("bottle-runner: {failed}\n")), failed);
        assert_eq!(error_of("bottle-runner: no image i\n"), "no image i");
        assert_eq!(error_of("something else\n"), "something else");
    }
}
