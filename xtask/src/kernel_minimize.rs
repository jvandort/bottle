//! `cargo xtask kernel-minimize`: which of the kernel's options a bottle still needs, found by
//! trial. Each option xtask/kernel's fragments set for ARCH is dropped in turn: the kernel is built
//! without it (see own_kernel.rs), a Debian bottle boots on it, and a command runs in the bottle. An
//! option the bottle works without is dropped for good, and the next is tried without it too. One
//! it fails without is kept, and what failed is printed: what the command said, else the end of
//! the console. Ends with what was kept.
//!
//!     cargo xtask kernel-minimize --arch ARCH [--test COMMAND] [--with CONFIG_A=y]...
//!         [--only CONFIG_A]... [--start-arg ARG]...
//!
//! COMMAND is what's run, a shell's (`uname -r` by default): `apt-get update` with
//! `--start-arg --net-direct` finds what a bottle's network needs, say. `--with` adds an option
//! to every trial's. `--only` tries dropping only the options named. `--start-arg` is given to
//! bottle-runner's `vm start`.
//!
//! On Linux with KVM, for this machine's architecture, after `cargo xtask dist`, whose
//! bottle-runner boots the bottles. They're its own, in $CARGO_TARGET_DIR's kernel-minimize, as is
//! the kernel's build, apart from `cargo xtask kernel`'s. A trial takes a minute or so.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use super::own_kernel::{LINUX_RELEASE, build_kernel, fragments, linux_source};
use super::{Result, step, target};

/// What it's asked to do.
struct Minimize {
    arch: String,
    test: String,
    with: Vec<String>,
    only: Vec<String>,
    start_args: Vec<String>,
}

pub(super) fn kernel_minimize(args: &[String]) -> Result<()> {
    let asked = parse(args)?;
    let dir = target().join("kernel-minimize");
    let source = linux_source(&target().join("linux"))?;
    let trial = Trial {
        source: &source,
        build: source.with_file_name(format!("build-minimize-{LINUX_RELEASE}-{}", asked.arch)),
        out: dir.join("kernel"),
        home: dir.join("home"),
        runner: target().join("dist/bottle-runner"),
        asked: &asked,
    };
    if !trial.runner.exists() {
        return Err(format!(
            "no {}: cargo xtask dist first",
            trial.runner.display()
        ));
    }
    trial.debian()?;

    let mut kept: Vec<String> = fragments(&asked.arch)?
        .lines()
        .filter(|line| line.starts_with("CONFIG_"))
        .map(str::to_string)
        .chain(asked.with.iter().cloned())
        .collect();
    step("the fragments as they are");
    if let Err(why) = trial.run(&kept) {
        return Err(format!(
            "the bottle fails on the fragments as they are: {why}"
        ));
    }
    let tried: Vec<String> = kept
        .iter()
        .filter(|option| asked.only.is_empty() || asked.only.contains(&name(option).into()))
        .cloned()
        .collect();
    for option in tried {
        step(&format!("without {option}"));
        let rest: Vec<String> = kept.iter().filter(|o| **o != option).cloned().collect();
        match trial.run(&rest) {
            Ok(()) => {
                eprintln!("xtask: dropped {option}: the bottle works without it");
                kept = rest;
            }
            Err(why) => eprintln!("xtask: kept {option}: {why}"),
        }
    }
    println!("kept:");
    for option in &kept {
        println!("  {option}");
    }
    Ok(())
}

fn parse(args: &[String]) -> Result<Minimize> {
    let mut asked = Minimize {
        arch: std::env::consts::ARCH.into(),
        test: "uname -r".into(),
        with: vec![],
        only: vec![],
        start_args: vec![],
    };
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let mut value = || args.next().cloned().ok_or(format!("{arg} needs a value"));
        match arg.as_str() {
            "--arch" => asked.arch = value()?,
            "--test" => asked.test = value()?,
            "--with" => asked.with.push(value()?),
            "--only" => asked.only.push(name(&value()?).into()),
            "--start-arg" => asked.start_args.push(value()?),
            _ => return Err(format!("unknown option {arg}")),
        }
    }
    if asked.arch != std::env::consts::ARCH {
        return Err(format!(
            "bottles here boot only {}'s kernel",
            std::env::consts::ARCH
        ));
    }
    Ok(asked)
}

/// An option's name: CONFIG_A, of CONFIG_A=y.
fn name(option: &str) -> &str {
    option.split('=').next().unwrap()
}

/// What a trial builds, where, and what boots it.
struct Trial<'a> {
    source: &'a Path,
    build: PathBuf,
    out: PathBuf,
    home: PathBuf,
    runner: PathBuf,
    asked: &'a Minimize,
}

impl Trial<'_> {
    /// Debian's disk, pulled if the bottles' home hasn't it.
    fn debian(&self) -> Result<()> {
        let disks = self
            .runner(&["disk", "ls"])
            .output()
            .map_err(|e| e.to_string())?;
        if !String::from_utf8_lossy(&disks.stdout).contains("debian") {
            step("Debian's disk");
            ok(&mut self.runner(&["oci", "pull", "debian:trixie-slim", "debian", "--size", "8"]))?;
        }
        Ok(())
    }

    /// Whether a bottle works on the kernel built with `options`: why not, if it doesn't.
    fn run(&self, options: &[String]) -> Result<()> {
        let wanted: String = options.iter().map(|o| format!("{o}\n")).collect();
        build_kernel(
            self.source,
            &self.asked.arch,
            &wanted,
            &self.build,
            &self.out,
        )
        .map_err(|e| format!("the kernel doesn't build: {e}"))?;
        let _ = self.runner(&["vm", "delete", "m", "-f"]).output();
        let _ = self.runner(&["disk", "rm", "m"]).output();
        ok(&mut self.runner(&["disk", "create", "m", "--size", "8", "--parent", "debian"]))?;
        ok(&mut self.runner(&["vm", "create", "m", "--disk", "m:/"]))?;
        let mut start = self.runner(&["vm", "start", "m"]);
        start
            .args(&self.asked.start_args)
            .env("BOTTLE_KERNEL", self.out.join("kernel"));
        let worked = ok(&mut start).and_then(|_| {
            ok(self
                .runner(&["vm", "exec", "m", "--", "timeout", "90", "sh", "-c"])
                .arg(&self.asked.test))
            .map(drop)
        });
        let console =
            fs::read_to_string(self.home.join("krun/machines/m/console.log")).unwrap_or_default();
        let _ = self.runner(&["vm", "stop", "m"]).output();
        let _ = self.runner(&["vm", "delete", "m", "-f"]).output();
        worked.map_err(|said| match said.trim().is_empty() {
            true => last_lines(&console, 3),
            false => last_lines(&said, 3),
        })
    }

    fn runner(&self, args: &[&str]) -> Command {
        let mut command = Command::new(&self.runner);
        command.args(args).env("BOTTLE_VM_HOME", &self.home);
        command
    }
}

/// What `command` printed, if it succeeded; else what it said, as the error.
fn ok(command: &mut Command) -> Result<Output> {
    let output = command.output().map_err(|e| e.to_string())?;
    match output.status.success() {
        true => Ok(output),
        false => Err(format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )),
    }
}

/// The last `n` lines of `text` that say something, as one: not blank, and not a kernel's stack
/// trace or register dump, which follow its panic.
fn last_lines(text: &str, n: usize) -> String {
    let says = |line: &&str| {
        // What the kernel said, past its timestamp.
        let said = line.split_once("] ").map_or(*line, |(_, said)| said);
        // A register's value: RIP:, R08:, CR2:.
        let register = said.len() > 3
            && said.as_bytes()[3] == b':'
            && said.as_bytes()[..3].iter().all(u8::is_ascii_alphanumeric);
        let dump = [
            "Call Trace",
            "<TASK>",
            "</TASK>",
            "Kernel Offset",
            "---[ end",
            "CPU: ",
            "Hardware name",
            "Code: ",
        ];
        !said.trim().is_empty()
            && !said.starts_with(' ')
            && !register
            && !dump.iter().any(|d| said.starts_with(d))
    };
    let lines: Vec<&str> = text.lines().filter(says).collect();
    lines[lines.len().saturating_sub(n)..].join(" / ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_is_told_without_its_stack_trace() {
        let console = "[    0.09] Run /init.krun as init process\n\
                       [    0.09] Kernel panic - not syncing: Requested init /init.krun failed (error -8).\n\
                       [    0.09] CPU: 0 UID: 0 PID: 1 Comm: swapper/0 Not tainted 7.4.0 #1\n\
                       [    0.09] Call Trace:\n\
                       [    0.09]  <TASK>\n\
                       [    0.09]  panic+0x1/0x2\n\
                       [    0.09] RIP: 0010:x\n\
                       [    0.09] R08: 0000\n\
                       [    0.09]  </TASK>\n\
                       [    0.09] Kernel Offset: disabled\n\n";
        assert_eq!(
            last_lines(console, 2),
            "[    0.09] Run /init.krun as init process / [    0.09] Kernel panic - not syncing: \
             Requested init /init.krun failed (error -8)."
        );
    }
}
