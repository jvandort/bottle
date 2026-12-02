//! curate: two lines, a working line you write on and a clean line you ship (see README.md).
//!
//! It replaces the Python curate in curate/curate/, which stays only until its tests are
//! migrated, since a few of them import it.

/// A line on stdout. A reader that went away, such as `| head`, isn't curate's failure.
#[macro_export]
macro_rules! say {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout(), $($arg)*);
    }};
}

mod base;
mod branches;
mod carry;
mod cli;
mod commands;
mod error;
mod executable;
mod fixup;
mod gitcmd;
mod gitverb;
mod hooks;
mod integrate;
mod modes;
mod pick;
mod review;
mod start;
mod state;
mod timing;
mod transfer;
mod ui;
mod upstream;

use std::process::ExitCode;

fn main() -> ExitCode {
    timing::start();
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let code = cli::run(&args);
    // A hook git fires under curate's own git returns before doing anything, and the call that
    // fired it already carries its cost.
    if !(args.first().is_some_and(|verb| verb == "hook") && hooks::under_curate()) {
        timing::flush(&args, &code.to_string());
    }
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}
