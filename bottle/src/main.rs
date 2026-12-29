//! bottle: threads of work in bottles, each one a bottle, a lane for its commits, and Claude. What
//! you type is cli.rs's (clap); a thread is threads.rs's, its bottle is bottles.rs's (through
//! engine.rs), what serves the bottles serve/'s.
//!
//! Beside the commands a person types (`bottle --help`), it's its own helper, as bottle runs it:
//!
//!     bottle serve --control PATH --service NAME=PATH... [--restore]   (bottle serve itself)
//!     bottle ssh-relay WHAT COMMAND...   (an ssh connection bottle serve took)
//!     bottle hook pre-receive|post-receive   (git's, for a bottle's push)
//!     bottle hook lane-pre-receive   (git's, for the user's push to a thread's lane)
//!
//! It runs the VM side's code (vm/) only by running bottle-runner: here ($BOTTLE_RUNNER, else bottle-runner on PATH),
//! for the distributions beside it, and on a runner, over ssh. Its state is in bottle's home,
//! $BOTTLE_HOME, else ~/.bottle. Its own failures say why on stderr, a line starting `bottle: error: `.

mod activity;
mod addresses;
mod advice;
mod auth;
mod bottles;
mod broker;
mod builds;
mod changes;
mod cli;
mod control;
mod credentials;
mod daemon;
mod engine;
mod features;
mod from_folio;
mod git;
mod git_hooks;
mod hook;
mod idle;
mod images;
mod interrupt;
mod lanes;
mod log;
mod machines;
mod migrate;
mod notes;
mod obsidian;
mod peers;
mod progress;
mod pushes;
mod remnants;
mod remotes;
mod repos;
mod review;
mod routes;
mod runner;
mod runners;
mod serve;
mod services;
mod shell;
mod sizes;
mod snapshots;
mod specs;
mod store;
#[cfg(test)]
mod tempdir;
mod threads;
mod timing;
mod units;
mod updates;

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

/// What this program exits when it fails, as bottle-runner does.
const FAILED: u8 = 255;

fn main() -> ExitCode {
    let all: Vec<String> = env::args().collect();
    let mut args = all.iter().skip(1).cloned();
    // What image sweeps ask of threads, which know what's wanted.
    builds::sweeping(builds::Sweeping {
        wanted: threads::wanted,
        first: threads::delete_left_sidecars,
    });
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

/// bottle's home: $BOTTLE_HOME, else ~/.bottle.
fn home() -> PathBuf {
    env::var_os("BOTTLE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env::var_os("HOME").unwrap_or_default()).join(".bottle"))
}

/// `s` quoted, for a message: as Rust writes a string's Debug, its specials escaped.
fn quoted(s: &str) -> String {
    format!("{s:?}")
}

/// `tar`, to pack an archive for a Linux machine: on a Mac, bsdtar without the extended attributes
/// and Mac metadata it adds (com.apple.provenance, say), which GNU tar there warns of, file by file.
fn packing_tar() -> std::process::Command {
    let mut tar = std::process::Command::new("tar");
    if cfg!(target_os = "macos") {
        tar.args(["--no-xattrs", "--no-mac-metadata"])
            .env("COPYFILE_DISABLE", "1");
    }
    tar
}

/// A version 4 UUID, as hex.
fn uuid() -> String {
    let mut bytes = [0u8; 16];
    if let Ok(mut random) = std::fs::File::open("/dev/urandom") {
        let _ = std::io::Read::read_exact(&mut random, &mut bytes);
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
