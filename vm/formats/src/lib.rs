//! What bottle-runner takes and gives, as Rust types: what a program that runs it (bottle, xtask)
//! writes and reads, and what bottle-runner itself, and bottle-vm in it, do, from one definition.
//! Types, and how they're sent: what's done with them is elsewhere (bottle-net's policy.rs decides
//! by a Policy).
//!
//! What's empty (an empty list, no value) is left out of what's written: it reads back the same.
//! What it takes is refused with a key it doesn't know: a misspelt one is an error, not a setting
//! silently missing. A machine keeps its policy, read again by a later bottle-vm: a change to
//! what one may have comes with a conversion of those kept.

pub mod image;
pub mod listing;
pub mod pack;
pub mod policy;
