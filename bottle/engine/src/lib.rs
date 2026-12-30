//! What bottle does: threads of work, their bottles, their lanes, the images and disks they're on, and
//! the runners those are at.
//!
//! What asks for it is somebody else's: the bottle program's commands, bottle serve's timers and
//! requests, and git's hooks (../src). Nothing here has a terminal, or knows who asked. An operation is
//! given a Task (task.rs), which says who's told how it goes and what cancels it, and most of them an
//! Engine made for that Task. A thread is threads/'s, and its bottle bottles/'s, through engine.rs.
//!
//! The modules that are public are those that something outside uses. The rest are the engine's own.

pub mod activity;
mod addresses;
mod advice;
pub mod auth;
pub mod bottles;
pub mod broker;
mod builds;
pub mod changes;
pub mod control;
pub mod credentials;
pub mod daemon;
pub mod engine;
pub mod features;
pub mod from_folio;
pub mod git;
mod git_hooks;
pub mod idle;
mod images;
pub mod lanes;
pub mod lock;
pub mod log;
pub mod machines;
pub mod migrate;
pub mod notes;
pub mod obsidian;
pub mod peers;
pub mod pushes;
pub mod remnants;
pub mod remotes;
pub mod repos;
pub mod review;
mod routes;
pub mod runner;
pub mod runners;
mod services;
pub mod shell;
pub mod sizes;
mod snapshots;
pub mod specs;
pub mod store;
pub mod task;
#[cfg(test)]
mod tempdir;
pub mod threads;
pub mod timing;
pub mod units;
mod updates;
pub mod zones;

use std::path::PathBuf;

pub use engine::Engine;

/// To be called once, first, by a program that has things done here.
pub fn ready() {
    // What image sweeps ask of threads, which know what's wanted.
    builds::sweeping(builds::Sweeping {
        wanted: threads::wanted,
        first: threads::delete_left_sidecars,
    });
}

/// bottle's home: $BOTTLE_HOME, else ~/.bottle.
pub fn home() -> PathBuf {
    std::env::var_os("BOTTLE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".bottle")
        })
}

/// This program, as a command line names it: $BOTTLE_CLI, if it's set, else the one running.
pub fn me() -> String {
    if let Some(given) = std::env::var("BOTTLE_CLI").ok().filter(|c| !c.is_empty()) {
        return given;
    }
    std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "bottle".into())
}

/// `s` quoted, for a message: as Rust writes a string's Debug, its specials escaped.
pub fn quoted(s: &str) -> String {
    format!("{s:?}")
}

/// `tar`, to pack an archive for a Linux machine: on a Mac, bsdtar without the extended attributes
/// and Mac metadata it adds (com.apple.provenance, say), which GNU tar there warns of, file by file.
pub fn packing_tar() -> std::process::Command {
    let mut tar = std::process::Command::new("tar");
    if cfg!(target_os = "macos") {
        tar.args(["--no-xattrs", "--no-mac-metadata"])
            .env("COPYFILE_DISABLE", "1");
    }
    tar
}

/// A version 4 UUID, as hex.
pub fn uuid() -> String {
    let mut bytes = [0u8; 16];
    if let Ok(mut random) = std::fs::File::open("/dev/urandom") {
        let _ = std::io::Read::read_exact(&mut random, &mut bytes);
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
