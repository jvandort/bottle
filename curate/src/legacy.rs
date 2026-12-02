//! The Python curate, for the commands not implemented here yet: the whole command line, handed
//! to legacy.py beside this crate, which this process becomes.
//!
//! The Python names curate in the hooks it installs, so it's told this curate's path. Otherwise
//! it would name its own launcher, and the hooks would bypass the Rust curate.

use std::ffi::OsString;
use std::os::unix::process::CommandExt;
use std::process::{Command, ExitCode};

use crate::executable;

const LAUNCHER: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/legacy.py");

pub fn run(args: &[OsString]) -> ExitCode {
    let error = Command::new("python3")
        .arg(LAUNCHER)
        .args(args)
        .env(executable::VARIABLE, executable::path())
        .exec();
    eprintln!("curate: couldn't run python3 {LAUNCHER}: {error}");
    ExitCode::FAILURE
}
