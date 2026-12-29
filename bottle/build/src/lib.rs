//! Disks made by running a machine on them. A build ([`Builds::build`]) makes a disk on another, or
//! a copy of one, a machine of bottle-vm's with it at /, runs steps there, and keeps the disk,
//! labelled, by the name it was asked for. An import ([`Builds::import`]) is the same with a tar
//! unpacked at / on a disk on nothing. The machine is gone after, however it ended, and the disk too
//! unless it's kept.
//!
//! What a disk is for, and when one is stale, is its maker's to say, in its labels.

use std::io;

mod build;
mod stall;

pub use build::{Builds, Context, On, Say, abandon, forget_left};

/// The label of a machine that's a build's: the pid of what's building.
const BUILD: &str = "bottle.build";

fn other(message: impl Into<String>) -> io::Error {
    io::Error::other(message.into())
}
