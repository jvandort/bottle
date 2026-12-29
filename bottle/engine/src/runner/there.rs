//! bottle-runner on a runner: what runs it there (`command`), and whether it was got to (`reached`).

use std::io;
use std::process::Command;

use crate::task::Task;

use super::ssh::Runner;

/// bottle-runner on runner `name` with `args`, ready to run: ssh there, over the runner's shared
/// connection, its distribution made current first (on that connection, once). `connect_timeout`
/// is how long to wait for it to answer, in seconds (None: the usual). `tty` is ssh's: Some(true)
/// for a terminal there, Some(false) for none. Refused if the runner's detached and doesn't answer,
/// or there's no runner `name`.
pub fn command(
    task: &Task,
    name: &str,
    connect_timeout: Option<u32>,
    args: &[String],
    tty: bool,
) -> io::Result<Command> {
    let mut runner = Runner::named(task, name)?;
    if let Some(seconds) = connect_timeout {
        runner.connect_timeout = seconds;
    }
    runner.ensure_dist()?;
    Ok(runner.cli(args, Some(tty)))
}

/// Refused, saying so, if what ran on runner `name` (as `command` made it) exited `code` because ssh
/// couldn't get there, having said `said` on stderr: not bottle-runner there failing.
pub fn reached(task: &Task, name: &str, code: Option<i32>, said: &str) -> io::Result<()> {
    let lines: Vec<&str> = said.lines().collect();
    Runner::new(task, name, "").reached_by(code, &lines)
}
