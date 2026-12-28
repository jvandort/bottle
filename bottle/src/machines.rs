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
//! Each function takes the bottle-runner it runs (`Cli`): this machine's, or a runner's (which this
//! program reaches over ssh, `on RUNNER`), a machine named as that bottle-runner names it. This
//! machine's is $BOTTLE_RUNNER's, else `bottle-runner` on PATH.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use bottle_formats::image::{Build, Image};
use bottle_formats::listing::{self, State};
use bottle_formats::policy::Policy;

/// Where bottle-runner runs: on this machine, or a runner's (reached through this program's `on`).
#[derive(Debug, Clone, PartialEq)]
pub enum Cli {
    Local,
    Runner {
        name: String,
        /// Seconds; None: `on`'s own.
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

/// `bottle vm ARGS...`: bottle-runner here, run with `args` in this process's place, so its terminal,
/// signals and exit status are its own.
pub fn exec_here(args: Vec<String>) -> std::process::ExitCode {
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

    /// The command line that runs bottle-runner with `args` there.
    pub fn command(&self, args: &[String]) -> Vec<String> {
        let mut command = match self {
            Cli::Local => vec![binary()],
            Cli::Runner {
                name,
                connect_timeout,
            } => {
                let mut command = vec![me(), "on".into()];
                if let Some(seconds) = connect_timeout {
                    command.extend(["--connect-timeout".into(), seconds.to_string()]);
                }
                command.push(name.clone());
                command
            }
        };
        command.extend(args.iter().cloned());
        command
    }

    /// What's said when the program this runs isn't there.
    pub fn missing(&self) -> String {
        match self {
            Cli::Local => format!(
                "no bottle-runner at {}: install it, or set BOTTLE_RUNNER (bin/bottle does, from a checkout)",
                binary()
            ),
            Cli::Runner { .. } => format!("no bottle at {}: install it, or set BOTTLE_CLI", me()),
        }
    }

    /// bottle-runner with `args` there, its output read, `input` its stdin (else nothing).
    pub fn run(&self, args: &[String], input: Option<&[u8]>) -> Result<Output, String> {
        let command = self.command(args);
        let mut cli = Command::new(&command[0]);
        crate::interrupt::guard(&mut cli)?;
        let mut child = cli
            .args(&command[1..])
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
        let line = crate::timing::line(command.iter().map(std::ffi::OsStr::new));
        let output = crate::timing::timed(|| line, || child.wait_with_output())
            .map_err(|e| e.to_string())?;
        let _ = writer.join();
        Ok(output)
    }
}

/// What bottle-runner's own messages start with: what it says of machines and disks is bottle-vm's,
/// which is in it.
pub const SAYS: [&str; 2] = ["bottle-runner: ", "bottle-vm: "];

/// bottle-runner's or this program's message, from the last line either wrote on stderr
/// ("bottle-vm: ...", "bottle: error: ..."), else stderr as it is.
pub fn error_of(stderr: &str) -> String {
    let stderr = stderr.trim();
    for line in stderr.lines().rev() {
        for program in SAYS.iter().chain(&["bottle: error: "]) {
            if let Some(message) = line.strip_prefix(program) {
                return message.to_string();
            }
        }
    }
    stderr.to_string()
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

/// The images there, oldest first.
pub fn images(cli: &Cli) -> Result<Vec<Image>, String> {
    let listed = run(cli, &strings(&["images", "--json"]), None)?;
    serde_json::from_str(&listed).map_err(|e| format!("bottle-runner images: {e}"))
}

/// Has bottle-runner make `build`'s image, or find it made, `tar` being its context, and what's said
/// of it given to `say` as it comes. Its stdin stays open till it's done: closed, as it is if this
/// process is interrupted, or dies, the build ends, and leaves nothing.
pub fn build(
    build: &Build,
    tar: &[u8],
    cli: &Cli,
    say: &mut dyn FnMut(&[u8]),
) -> Result<Image, String> {
    let command = cli.command(&strings(&["image", "build"]));
    let mut building = Command::new(&command[0]);
    crate::interrupt::guard(&mut building)?;
    let mut child = building
        .args(&command[1..])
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
        return serde_json::from_str(&made).map_err(|e| format!("bottle-runner image build: {e}"));
    }
    crate::interrupt::check()?;
    Err(error_of(&String::from_utf8_lossy(&said)))
}

/// Deletes the images named in `stale`, but for what a machine or another image is on, and every disk
/// no image is left on: the names of the images that went.
pub fn remove_images(stale: &[String], cli: &Cli) -> Result<Vec<String>, String> {
    let args = [&strings(&["image", "rm"]), stale].concat();
    Ok(run(cli, &args, None)?.lines().map(String::from).collect())
}

/// A repo's objects, mounted read-only at `target`.
#[derive(Debug, Clone, PartialEq)]
pub struct Mount {
    pub source: PathBuf,
    pub target: String,
}

/// What a machine is made with.
pub struct Create<'a> {
    pub name: &'a str,
    pub image: &'a str,
    pub mounts: Vec<Mount>,
    pub env: BTreeMap<String, String>,
    /// MiB; None: bottle-vm's default. It has all its host's CPUs.
    pub memory_mib: Option<u64>,
    /// GiB; None: bottle-vm's default.
    pub disk_gib: Option<u64>,
    /// Whether it can run VMs of its own.
    pub nested: bool,
    pub user: Option<&'a str>,
    pub workdir: Option<&'a str>,
    pub labels: BTreeMap<String, String>,
}

/// Create a stopped machine on `image` (by its name, where the machine is), its mounts read-only. The disk is its own, sparse, where what the machine writes goes. `user` and
/// `workdir` are who and where its commands run unless they say; `labels`, what `bottle-runner ls`
/// shows of it; `network`, the policy every connection it makes is decided by, kept with it.
pub fn create(machine: &Create, network: &Policy, cli: &Cli) -> Result<(), String> {
    let mut args = strings(&["create", machine.name, "--image", machine.image]);
    if let Some(mib) = machine.memory_mib {
        args.extend(["--mem".into(), mib.to_string()]);
    }
    if let Some(gib) = machine.disk_gib {
        args.extend(["--storage".into(), gib.to_string()]);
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
    for (key, value) in &machine.env {
        args.extend(["-e".into(), format!("{key}={value}")]);
    }
    args.extend(["--network".into(), "-".into()]);
    run(cli, &args, Some(policy_json(network).as_bytes()))?;
    Ok(())
}

/// Give a stopped machine the policy its connections are decided by (one made before it had one,
/// say).
pub fn configure(machine: &str, network: &Policy, cli: &Cli) -> Result<(), String> {
    run(
        cli,
        &strings(&["configure", machine, "--network", "-"]),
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
        &strings(&["configure", machine, "--mem", &mib, nested]),
        None,
    )?;
    Ok(())
}

fn policy_json(policy: &Policy) -> String {
    serde_json::to_string(policy).expect("a policy is JSON")
}

/// Start a machine: by the policy it was made with, nothing else needed.
pub fn start(machine: &str, cli: &Cli) -> Result<(), String> {
    run(cli, &strings(&["start", machine]), None)?;
    Ok(())
}

/// Stop a running machine, its disk kept.
pub fn stop(machine: &str, cli: &Cli) -> Result<(), String> {
    run(cli, &strings(&["stop", machine]), None)?;
    Ok(())
}

/// Delete a machine; a no-op if there's none.
pub fn delete(machine: &str, cli: &Cli) -> Result<(), String> {
    if state(machine, cli)?.is_some() {
        run(cli, &strings(&["delete", machine, "-f"]), None)?;
    }
    Ok(())
}

/// Every machine there, whoever made them, by name: its state, as state says it.
pub fn states(cli: &Cli) -> Result<BTreeMap<String, State>, String> {
    let listed = run(cli, &strings(&["ls", "--json"]), None)?;
    let machines: Vec<listing::Machine> = serde_json::from_str(if listed.trim().is_empty() {
        "[]"
    } else {
        &listed
    })
    .map_err(|e| format!("bottle-runner ls: {e}"))?;
    Ok(machines.into_iter().map(|m| (m.name, m.state)).collect())
}

/// Where `machine` is; None if there's no such machine.
pub fn state(machine: &str, cli: &Cli) -> Result<Option<State>, String> {
    match run(cli, &strings(&["status", machine, "--json"]), None) {
        Ok(said) => {
            let status: listing::Status =
                serde_json::from_str(&said).map_err(|e| format!("bottle-runner status: {e}"))?;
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
}

/// bottle-runner's exec arguments.
pub fn exec_args(machine: &str, argv: &[String], how: &Exec) -> Vec<String> {
    let mut args = vec!["exec".to_string(), machine.to_string()];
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

/// The command line that runs `argv` in a machine with stdin attached (and a terminal, if
/// `how.tty`), for other tools to run.
pub fn exec_command(machine: &str, argv: &[String], how: &Exec, cli: &Cli) -> Vec<String> {
    cli.command(&exec_args(machine, argv, how))
}

/// The machine's memory (memory_mib) and cores (cpus), as bottle-runner there sees them.
pub fn info(cli: &Cli) -> Result<listing::Info, String> {
    let said = run(cli, &strings(&["info", "--json"]), None)?;
    serde_json::from_str(&said).map_err(|e| format!("bottle-runner info: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tempdir;

    #[test]
    fn the_binary_is_bottle_runner_unless_named_and_a_runners_is_through_this_program() {
        let env = tempdir::isolated();
        tempdir::set(&env, "BOTTLE_RUNNER", "");
        assert_eq!(binary(), "bottle-runner");
        tempdir::set(&env, "BOTTLE_RUNNER", "/opt/bottle-runner");
        assert_eq!(binary(), "/opt/bottle-runner");
        tempdir::set(&env, "BOTTLE_CLI", "/opt/bottle");
        assert_eq!(
            Cli::runner("box").command(&["ls".into()]),
            ["/opt/bottle", "on", "box", "ls"]
        );
        let quick = Cli::Runner {
            name: "box".into(),
            connect_timeout: Some(3),
        };
        assert_eq!(
            quick.command(&[]),
            ["/opt/bottle", "on", "--connect-timeout", "3", "box"]
        );
        tempdir::set(&env, "BOTTLE_CLI", "");
    }

    #[test]
    fn an_exec_as_bottle_runner_takes_it() {
        let how = Exec {
            user: Some("genie"),
            workdir: Some("/workspace"),
            env: BTreeMap::from([("A".into(), "1".into())]),
            tty: true,
        };
        assert_eq!(
            exec_args("m", &["git".into(), "push".into()], &how),
            [
                "exec",
                "m",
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
    fn its_message_is_the_last_line_it_said() {
        assert_eq!(
            error_of("warming up\nbottle-vm: no machine m\n"),
            "no machine m"
        );
        assert_eq!(error_of("bottle-runner: no image i\n"), "no image i");
        assert_eq!(error_of("something else\n"), "something else");
    }
}
