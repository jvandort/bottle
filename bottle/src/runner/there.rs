//! bottle-runner on a runner: what bottle asks of one (`command`, `reached`), and `bottle vm --runner
//! NAME ARGS...`, bottle-runner's ARGS there as you'd run it there (`passthrough`).

use std::os::unix::process::CommandExt;
use std::process::{Command, ExitCode, Stdio};
use std::{io, thread};

use crate::FAILED;

use super::ssh::Runner;

/// bottle-runner on runner `name` with `args`, ready to run: ssh there, over the runner's shared
/// connection, its distribution made current first (on that connection, once). `connect_timeout`
/// is how long to wait for it to answer, in seconds (None: the usual). `tty` is ssh's: Some(true)
/// for a terminal there, Some(false) for none. Refused if the runner's detached and doesn't answer,
/// or there's no runner `name`.
pub fn command(
    name: &str,
    connect_timeout: Option<u32>,
    args: &[String],
    tty: bool,
) -> io::Result<Command> {
    let mut runner = Runner::named(name)?;
    if let Some(seconds) = connect_timeout {
        runner.connect_timeout = seconds;
    }
    runner.ensure_dist()?;
    Ok(runner.cli(args, Some(tty)))
}

/// Refused, saying so, if what ran on runner `name` (as `command` made it) exited `code` because ssh
/// couldn't get there, having said `said` on stderr: not bottle-runner there failing.
pub fn reached(name: &str, code: Option<i32>, said: &str) -> io::Result<()> {
    let lines: Vec<&str> = said.lines().collect();
    Runner::new(name, "").reached_by(code, &lines)
}

/// `bottle vm --runner NAME ARGS...`: bottle-runner's ARGS on runner NAME, its output, exit status
/// and (for `exec -t` and `shell`) terminal this process's.
pub fn passthrough(name: &str, args: &[String]) -> ExitCode {
    let run = || -> io::Result<ExitCode> {
        // Attached wholly, a terminal and all: this process becomes the ssh.
        let first = args.iter().find(|a| *a != "vm");
        let attached = first.is_some_and(|a| a == "shell")
            || (first.is_some_and(|a| a == "exec") && args.iter().any(|a| a == "-t"));
        if attached {
            return Err(command(name, None, args, true)?.exec());
        }
        let mut child = command(name, None, args, false)?
            .stderr(Stdio::piped())
            .spawn()?;
        // What it says, said here as it says it; its last lines kept, to tell ssh's failure
        // from its own.
        let stderr = child.stderr.take().unwrap();
        let said = thread::spawn(move || {
            let mut kept: Vec<String> = Vec::new();
            for line in io::BufRead::lines(io::BufReader::new(stderr)).map_while(Result::ok) {
                eprintln!("{line}");
                kept.push(line);
                if kept.len() > 20 {
                    kept.remove(0);
                }
            }
            kept
        });
        let status = child.wait()?;
        let said = said.join().unwrap_or_default().join("\n");
        reached(name, status.code(), &said)?;
        Ok(ExitCode::from(status.code().unwrap_or(1) as u8))
    };
    run().unwrap_or_else(|e| {
        eprintln!("bottle: error: {e}");
        ExitCode::from(FAILED)
    })
}
