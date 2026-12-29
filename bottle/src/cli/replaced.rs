//! This process replaced by another program, whose terminal, signals, and exit status are then this
//! one's: a session attached to, a command run in a bottle, and bottle-runner's own commands. What to
//! run is the engine's to say, and only the CLI, which has nothing left to do, is replaced by it.

use std::convert::Infallible;
use std::io::{BufRead, BufReader, IsTerminal, Write};
use std::os::unix::process::CommandExt;
use std::process::{Command, ExitCode, Stdio};

use crate::FAILED;
use bottle_engine::runners::LOCAL;
use bottle_engine::task::Task;
use bottle_engine::{machines, runner};

/// This process replaced by `command`, its terminal's title `title` if it's given: returns only why it
/// couldn't be.
pub(super) fn by(
    task: &Task,
    mut command: Command,
    title: Option<&str>,
) -> Result<Infallible, String> {
    let line = machines::argv(&command);
    task.check()?;
    let mut out = std::io::stdout();
    // As xterm's OSC 0 sets it. Claude in the bottle doesn't set one (the claude feature's managed
    // settings), so it stays while attached.
    if let Some(title) = title.filter(|_| out.is_terminal()) {
        let _ = write!(out, "\x1b]0;{title}\x07");
    }
    // What's buffered goes with this process.
    let _ = out.flush();
    bottle_engine::timing::becoming();
    bottle_engine::log::log!(
        "command",
        "becomes {}",
        line.iter()
            .map(|w| bottle_engine::shell::quote(w))
            .collect::<Vec<_>>()
            .join(" ")
    );
    let error = command.exec();
    Err(format!("{}: {error}", line[0]))
}

/// `bottle vm [--runner RUNNER] ARGS...`, and `bottle disk`: bottle-runner's `command` (`vm`, `disk`)
/// with `args`, as if run there yourself, its output, exit status, and terminal this process's. Here
/// unless a runner's named (`local` is here).
pub(super) fn by_bottle_runner(task: &Task, command: &str, mut args: Vec<String>) -> ExitCode {
    let mut runner = None;
    if args.first().is_some_and(|a| a == "--runner") {
        let Some(named) = args.get(1).cloned() else {
            return crate::usage_error(&format!("{command} [--runner RUNNER] ARGS..."));
        };
        args.drain(..2);
        runner = Some(named).filter(|r| r != LOCAL);
    }
    args.insert(0, command.to_string());
    let ran = match runner {
        Some(runner) => there(task, &runner, &args),
        None => {
            let binary = machines::binary();
            let error = Command::new(&binary).args(args).exec();
            Err(format!("{binary}: {error}"))
        }
    };
    ran.unwrap_or_else(|e| {
        eprintln!("bottle: error: {e}");
        ExitCode::from(FAILED)
    })
}

/// bottle-runner's `args` on runner `name`. This process is replaced only by one that's attached
/// wholly, a terminal and all (`exec -t`, and `shell`). Any other is waited for, to tell ssh's failure
/// from bottle-runner's.
fn there(task: &Task, name: &str, args: &[String]) -> Result<ExitCode, String> {
    let said = |e: std::io::Error| e.to_string();
    let first = args.iter().find(|a| *a != "vm");
    let attached = first.is_some_and(|a| a == "shell")
        || (first.is_some_and(|a| a == "exec") && args.iter().any(|a| a == "-t"));
    let mut command = runner::command(task, name, None, args, attached).map_err(said)?;
    if attached {
        return Err(command.exec().to_string());
    }
    let mut child = command.stderr(Stdio::piped()).spawn().map_err(said)?;
    // What it says, said here as it says it; its last lines kept.
    let stderr = child.stderr.take().unwrap();
    let telling = std::thread::spawn(move || {
        let mut kept: Vec<String> = Vec::new();
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            eprintln!("{line}");
            kept.push(line);
            if kept.len() > 20 {
                kept.remove(0);
            }
        }
        kept
    });
    let status = child.wait().map_err(said)?;
    let last = telling.join().unwrap_or_default().join("\n");
    runner::reached(task, name, status.code(), &last).map_err(said)?;
    Ok(ExitCode::from(status.code().unwrap_or(1) as u8))
}
