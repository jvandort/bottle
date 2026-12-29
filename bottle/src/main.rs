//! bottle: threads of work in bottles, each one a bottle, a lane for its commits, and Claude. This
//! program is what asks for things to be done, and bottle-engine (engine/) is what does them. What you
//! type is cli/'s (clap), what serves the bottles serve/'s, and what git asks of a push hook.rs's.
//!
//! Beside the commands a person types (`bottle --help`), it's its own helper, as bottle runs it:
//!
//!     bottle serve --control PATH --service NAME=PATH... [--restore]   (bottle serve itself)
//!     bottle ssh-relay WHAT COMMAND...   (an ssh connection bottle serve took)
//!     bottle hook pre-receive|post-receive   (git's, for a bottle's push)
//!     bottle hook lane-pre-receive   (git's, for the user's push to a thread's lane)
//!
//! The engine runs the VM side's code (vm/) only by running bottle-runner: here ($BOTTLE_RUNNER, else bottle-runner on PATH),
//! for the distributions beside it, and on a runner, over ssh. Its state is in bottle's home,
//! $BOTTLE_HOME, else ~/.bottle. Its own failures say why on stderr, a line starting `bottle: error: `.

mod cli;
mod hook;
mod serve;
// The engine's tests', which use the rest of it.
#[cfg(test)]
#[allow(dead_code)]
#[path = "../engine/src/tempdir.rs"]
mod tempdir;

use std::env;
use std::process::ExitCode;

/// What this program exits when it fails, as bottle-runner does.
const FAILED: u8 = 255;

fn main() -> ExitCode {
    let all: Vec<String> = env::args().collect();
    let mut args = all.iter().skip(1).cloned();
    bottle_engine::ready();
    match all.get(1).map(String::as_str) {
        // bottle serve itself, as bottle starts it; `serve start|restart|stop` are bottle's commands.
        Some("serve")
            if !matches!(
                all.get(2).map(String::as_str),
                Some("start" | "restart" | "stop" | "-h" | "--help") | None
            ) =>
        {
            serve::main(args.by_ref().skip(1))
        }
        Some(serve::ssh::RELAY) => serve::ssh::relay_main(args.by_ref().skip(1)),
        Some("hook") => hook::main(args.by_ref().skip(1)),
        _ => cli::main(all),
    }
}

fn usage_error(usage: &str) -> ExitCode {
    eprintln!("bottle: error: usage: {usage}");
    ExitCode::from(2)
}
