//! curate: two lines, a working line you write on and a clean line you ship (see README.md).
//!
//! The Rust curate, replacing the Python one in curate/curate/ a command at a time. A command
//! not implemented here yet goes to the Python, whole (legacy.rs).

// While the port is under way, some of what's ported is only used by what isn't yet.
#![allow(dead_code)]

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
mod legacy;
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
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let strings: Option<Vec<String>> = args.iter().map(|a| a.to_str().map(String::from)).collect();
    match strings {
        Some(strings) if cli::ported(&strings) => {
            let code = cli::run(&strings);
            // A hook git fires under curate's own git returns before doing anything, and the call
            // that fired it already carries its cost.
            if !(strings.first().is_some_and(|verb| verb == "hook") && hooks::under_curate()) {
                timing::flush(&strings, &code.to_string());
            }
            ExitCode::from(u8::try_from(code).unwrap_or(1))
        }
        _ => {
            eprintln!("curate: {}", legacy::run(&args));
            ExitCode::FAILURE
        }
    }
}
