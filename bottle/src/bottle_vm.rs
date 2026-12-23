//! Bottles as bottle-vm's machines: every `bottle-vm` invocation bottle makes, but serve's.
//!
//! bottle-vm runs each machine as a libkrun VM of its own, booting the image's stage disks stacked
//! by overlayfs, with bottle's agent as its init. bottle relies on, and tests/test_krun_contract.py
//! checks: decided egress (a machine decides each TCP connection by the policy it was made with,
//! caching what it says, and gives what it routes to bottle serve's sockets; it has no UDP); DNS,
//! answered in the guest from the runner's resolver at the time of each lookup; exec, its stdin,
//! stdout and stderr streamed, and exit status kept; read-only mounts, the image's environment and
//! -e reaching every exec, and a disk kept across stops.
//!
//! Each function takes the bottle-vm it runs (`Cli`): this machine's, or a runner's (which this
//! program reaches over ssh, `on RUNNER`), a machine named as that bottle-vm names it. This
//! machine's is $BOTTLE_VM's, else `bottle-vm` on PATH.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Instant;

use bottle_formats::listing::{self, State};
use bottle_formats::policy::Policy;
use bottle_formats::recipe::{self, Recipe};

/// Where bottle-vm runs: on this machine, or a runner's (reached through this program's `on`).
#[derive(Debug, Clone, PartialEq)]
pub enum Cli {
    Local,
    Runner {
        name: String,
        /// Seconds; None: `on`'s own.
        connect_timeout: Option<u32>,
    },
}

/// bottle-vm here: $BOTTLE_VM's, else the one beside this program (a distribution's), else the
/// one on PATH.
pub fn binary() -> String {
    if let Some(given) = std::env::var("BOTTLE_VM").ok().filter(|b| !b.is_empty()) {
        return given;
    }
    std::env::current_exe()
        .ok()
        .map(|me| me.with_file_name("bottle-vm"))
        .filter(|beside| beside.is_file())
        .map_or_else(|| "bottle-vm".into(), |beside| beside.display().to_string())
}

/// `bottle vm ARGS...`: bottle-vm here, run with `args` in this process's place, so its terminal,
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

/// A failure bottle-vm said: no such machine, or anything else.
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

    /// The command line that runs bottle-vm with `args` there.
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
                "no bottle-vm at {}: install it, or set BOTTLE_VM (bin/bottle does, from a checkout)",
                binary()
            ),
            Cli::Runner { .. } => format!("no bottle at {}: install it, or set BOTTLE_CLI", me()),
        }
    }

    /// bottle-vm with `args` there, its output read, `input` its stdin (else nothing).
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

    /// `bottle-vm image build` of `recipe`, `context` mounted where its mount says, by
    /// `network`'s policy, tagged `tag`: its progress on this process's stderr, each line with how
    /// long the build had taken as it began (stamp), the disks it made on stdout. What's said is
    /// kept in a log of the build's own too (log::build), and how it ended.
    pub fn build(
        &self,
        recipe: &Recipe,
        network: &Policy,
        context: &Path,
        mount: &str,
        tag: &str,
    ) -> Result<Output, String> {
        let here = tempdir()?;
        let mut made = recipe.clone();
        let source = context
            .canonicalize()
            .unwrap_or_else(|_| context.to_path_buf());
        made.mount = Some(recipe::Mount {
            source,
            target: mount.into(),
        });
        let write = |name: &str, json: String| {
            std::fs::write(here.join(name), json).map_err(|e| e.to_string())
        };
        write(
            "recipe.json",
            serde_json::to_string(&made).expect("a recipe is JSON"),
        )?;
        write("network.json", policy_json(network))?;
        let args: Vec<String> = [
            "image",
            "build",
            &format!("{}/recipe.json", here.display()),
            "--tag",
            tag,
            "--network",
            &format!("{}/network.json", here.display()),
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let command = self.command(&args);
        let mut cli = Command::new(&command[0]);
        crate::interrupt::guard(&mut cli)?;
        cli.args(&command[1..])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        crate::progress::leave();
        // Never fails a build: one without is as good.
        let mut kept = crate::log::build().ok();
        if let Some((log, path)) = &mut kept {
            let _ = writeln!(log, "Building {tag}");
            crate::log::write("images", &format!("{tag}'s build is in {}", path.display()));
        }
        let line = crate::timing::line(command.iter().map(std::ffi::OsStr::new));
        let began = Instant::now();
        let build = || {
            let mut child = cli.spawn()?;
            let said = child.stderr.take().unwrap();
            let mut log = kept.as_ref().and_then(|(log, _)| log.try_clone().ok());
            let stamping = std::thread::spawn(move || {
                let to = Both(std::io::stderr(), log.as_mut());
                stamp(said, to, began)
            });
            let output = child.wait_with_output();
            let _ = stamping.join();
            if let (Some((log, _)), Ok(output)) = (&mut kept, &output) {
                let took = began.elapsed().as_secs_f64();
                let _ = writeln!(log, "[{took:.1}s] Ended: {}", output.status);
            }
            output
        };
        let output = crate::timing::timed(|| line, build).map_err(|_| self.missing());
        let _ = std::fs::remove_dir_all(&here);
        output
    }
}

/// Writes to a terminal and a log: neither failing stops the other.
struct Both<A, B>(A, Option<B>);

impl<A: Write, B: Write> Write for Both<A, B> {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        if let Some(log) = &mut self.1 {
            let _ = log.write_all(data);
        }
        let _ = self.0.write_all(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        let _ = self.0.flush();
        Ok(())
    }
}

/// What a build says, passed on as it comes, each line after how long it was since `began` when the
/// line did: "[12.3s] ".
fn stamp(mut said: impl Read, mut to: impl Write, began: Instant) {
    let mut chunk = [0u8; 8192];
    let mut fresh = true;
    loop {
        let read = match said.read(&mut chunk) {
            Ok(0) => return,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return,
        };
        let mut out = Vec::with_capacity(read + 16);
        for part in chunk[..read].split_inclusive(|&b| b == b'\n') {
            if fresh {
                out.extend(format!("[{:.1}s] ", began.elapsed().as_secs_f64()).bytes());
            }
            out.extend(part);
            fresh = part.ends_with(b"\n");
        }
        // Read on even if it can't be written: the build would wait on a full pipe.
        let _ = to.write_all(&out).and_then(|()| to.flush());
    }
}

fn tempdir() -> Result<PathBuf, String> {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let path = std::env::temp_dir().join(format!(
        "build-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}

/// bottle-vm's or this program's message, from the last line either wrote on stderr
/// ("bottle-vm: ...", "bottle: error: ..."), else stderr as it is.
pub fn error_of(stderr: &str) -> String {
    let stderr = stderr.trim();
    for line in stderr.lines().rev() {
        for program in ["bottle-vm: ", "bottle: error: "] {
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
                "bottle-vm {} failed (exit {})",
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
    /// MiB; None: bottle-vm's default.
    pub memory_mib: Option<u64>,
    pub cpus: u64,
    /// GiB; None: bottle-vm's default.
    pub disk_gib: Option<u64>,
    pub user: Option<&'a str>,
    pub workdir: Option<&'a str>,
    pub labels: BTreeMap<String, String>,
}

/// Create a stopped machine from `image` (a tag in bottle-vm's store where the machine is), its
/// mounts read-only. The disk is its own, sparse, where what the machine writes goes. `user` and
/// `workdir` are who and where its commands run unless they say; `labels`, what `bottle-vm ls`
/// shows of it; `network`, the policy every connection it makes is decided by, kept with it.
pub fn create(machine: &Create, network: Option<&Policy>, cli: &Cli) -> Result<(), String> {
    let mut args = strings(&["create", machine.name, "--image", machine.image, "--cpus"]);
    args.push(machine.cpus.to_string());
    if let Some(mib) = machine.memory_mib {
        args.extend(["--mem".into(), mib.to_string()]);
    }
    if let Some(gib) = machine.disk_gib {
        args.extend(["--storage".into(), gib.to_string()]);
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
    let input = network.map(|n| {
        args.extend(["--network".into(), "-".into()]);
        policy_json(n)
    });
    run(cli, &args, input.as_deref().map(str::as_bytes))?;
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

fn policy_json(policy: &Policy) -> String {
    serde_json::to_string(policy).expect("a policy is JSON")
}

/// Start a machine: by the policy it was made with, nothing else needed.
pub fn start(machine: &str, cli: &Cli) -> Result<(), String> {
    run(cli, &strings(&["start", machine]), None)?;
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
    .map_err(|e| format!("bottle-vm ls: {e}"))?;
    Ok(machines.into_iter().map(|m| (m.name, m.state)).collect())
}

/// Where `machine` is; None if there's no such machine.
pub fn state(machine: &str, cli: &Cli) -> Result<Option<State>, String> {
    match run(cli, &strings(&["status", machine, "--json"]), None) {
        Ok(said) => {
            let status: listing::Status =
                serde_json::from_str(&said).map_err(|e| format!("bottle-vm status: {e}"))?;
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

/// bottle-vm's exec arguments.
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

/// The machine's memory (memory_mib) and cores (cpus), as bottle-vm there sees them.
pub fn info(cli: &Cli) -> Result<listing::Info, String> {
    let said = run(cli, &strings(&["info", "--json"]), None)?;
    serde_json::from_str(&said).map_err(|e| format!("bottle-vm info: {e}"))
}

/// bottle-vm `args` there, its stdout; its failure as images said one: `bottle-vm A B: stderr`.
pub fn images_cli(cli: &Cli, args: &[&str]) -> Result<String, String> {
    let output = cli.run(&strings(args), None)?;
    if !output.status.success() {
        return Err(format!(
            "bottle-vm {}: {}",
            args.iter().take(2).cloned().collect::<Vec<_>>().join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tempdir;

    #[test]
    fn a_builds_lines_say_when_they_began_however_they_come() {
        /// Each of what's left to say, a read each.
        struct Pieces(Vec<&'static str>);
        impl Read for Pieces {
            fn read(&mut self, into: &mut [u8]) -> std::io::Result<usize> {
                if self.0.is_empty() {
                    return Ok(0);
                }
                let piece = self.0.remove(0).as_bytes();
                into[..piece.len()].copy_from_slice(piece);
                Ok(piece.len())
            }
        }
        let began = Instant::now() - std::time::Duration::from_millis(12_300);
        let mut out = Vec::new();
        let said = Pieces(vec!["Fetch", "ing\nDone\n\n", "no newline"]);
        stamp(said, &mut out, began);
        let out = String::from_utf8(out).unwrap();
        // However long this took to run.
        let lines: Vec<&str> = out
            .split('\n')
            .map(|l| {
                let (time, rest) = l.strip_prefix('[').unwrap().split_once("s] ").unwrap();
                assert!(time.parse::<f64>().unwrap() >= 12.3, "{l}");
                assert_eq!(time.split_once('.').unwrap().1.len(), 1, "{l}");
                rest
            })
            .collect();
        assert_eq!(lines, ["Fetching", "Done", "", "no newline"]);
    }

    #[test]
    fn the_binary_is_bottle_vms_unless_named_and_a_runners_is_through_this_program() {
        let env = tempdir::isolated();
        tempdir::set(&env, "BOTTLE_VM", "");
        assert_eq!(binary(), "bottle-vm");
        tempdir::set(&env, "BOTTLE_VM", "/opt/bottle-vm");
        assert_eq!(binary(), "/opt/bottle-vm");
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
    fn an_exec_as_bottle_vm_takes_it() {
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
        assert_eq!(error_of("something else\n"), "something else");
    }
}
