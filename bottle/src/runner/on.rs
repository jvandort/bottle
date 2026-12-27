//! `on NAME COMMAND...`: bottle-runner's COMMAND there.

use std::os::unix::process::CommandExt;
use std::process::{ExitCode, Stdio};
use std::{io, thread};

use crate::FAILED;

use super::ssh::Runner;
use super::{CONNECT_TIMEOUT, USAGE};

/// `on [--connect-timeout SECONDS] NAME COMMAND [ARG]...`: bottle-runner's COMMAND on runner NAME
/// (see the module's doc): its exit status.
pub fn on(mut args: impl Iterator<Item = String>) -> ExitCode {
    let mut name = args.next();
    let mut connect_timeout = CONNECT_TIMEOUT;
    if name.as_deref() == Some("--connect-timeout") {
        match args.next().and_then(|s| s.parse().ok()) {
            Some(seconds) if seconds > 0 => connect_timeout = seconds,
            _ => return crate::usage_error(USAGE),
        }
        name = args.next();
    }
    let Some(name) = name else {
        return crate::usage_error(USAGE);
    };
    let args: Vec<String> = args.collect();
    if args.is_empty() {
        return crate::usage_error(USAGE);
    }
    let run = || -> io::Result<ExitCode> {
        let mut runner = Runner::named(&name)?;
        runner.connect_timeout = connect_timeout;
        runner.ensure_dist()?;
        // Attached wholly, a terminal and all: this process becomes the ssh.
        let attached = args[0] == "shell" || (args[0] == "exec" && args.iter().any(|a| a == "-t"));
        if attached {
            return Err(runner.cli(&args, Some(true)).exec());
        }
        let mut child = runner
            .cli(&args, Some(false))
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
        let said = said.join().unwrap_or_default();
        let lines: Vec<&str> = said.iter().map(String::as_str).collect();
        runner.reached_by(status.code(), &lines)?;
        Ok(ExitCode::from(status.code().unwrap_or(1) as u8))
    };
    run().unwrap_or_else(|e| {
        eprintln!("bottle: error: {e}");
        ExitCode::from(FAILED)
    })
}
