//! OCI images, from a registry: a reference resolved to the manifest for an architecture
//! ([`registry`]), what that and its config say ([`manifest`]), and its layer's tar, checked as it's
//! read. Only images of one layer are read: nothing here needs more yet.

use std::io;

pub mod manifest;
pub mod registry;

pub use manifest::{Image, Layer, RunConfig};
pub use registry::{Reference, Registry};

fn other(message: impl Into<String>) -> io::Error {
    io::Error::other(message.into())
}
