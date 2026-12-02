//! curate: two lines, a working line you write on and a clean line you ship (see README.md).
//!
//! The Rust curate, replacing the Python one in curate/curate/ a command at a time. Until a command
//! is implemented here, the whole command line goes to the Python (legacy.rs).

mod executable;
mod legacy;

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    legacy::run(&args)
}
