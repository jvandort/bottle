//! bottle-runner: what bottle runs where its machines are, on this machine, or on a runner, over
//! ssh. It wires together the libraries that know machines (bottle-vm), disks (bottle-disk, told here
//! which disks bottle-vm's machines have), disks made by running machines on them (bottle-build),
//! and registries' images (bottle-oci), each group of commands its library's. The libraries have no
//! command lines of their own, which are all here:
//!
//!     bottle-runner vm COMMAND ...            machines: create, start, exec, ls, ...
//!     bottle-runner disk COMMAND ...          disks: create, label, grow, rm, ls, ...
//!     bottle-runner build NAME (--parent DISK | --copy DISK) --size GIB [--label K=V]... < BUILD
//!     bottle-runner oci pull REF NAME --size GIB [--label K=V]...
//!
//! Only what needs this machine's disks, processes, or network is here. What a bottle's disks should
//! have, whether one is stale, and everything of the user's (repos, credentials, threads) is
//! bottle's to know, and it says what to do.

use std::io;
use std::process::ExitCode;

mod builds;
mod disk;
mod exec;
mod table;
mod vm;

/// This program's own failure, not a command's in a machine: as ssh has it.
const FAILED: u8 = 255;

const USAGE: &str = "usage: bottle-runner vm COMMAND ... | disk COMMAND ... \
    | build NAME (--parent DISK | --copy DISK) --size GIB [--label K=V]... \
    | oci pull REF NAME --size GIB [--label K=V]...";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // A machine's VM, its own process, which bottle-vm starts as this program with arguments of its own.
    if args.first().is_some_and(|a| a == "boot") {
        return bottle_vm::boot(args.into_iter().skip(1));
    }
    match run(&args) {
        Ok(exit) => exit,
        // Whoever read it stopped, and says why.
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => ExitCode::from(FAILED),
        Err(e) => {
            eprintln!("bottle-runner: {e}");
            ExitCode::from(FAILED)
        }
    }
}

fn run(args: &[String]) -> io::Result<ExitCode> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    // What bottle-vm kept where it no longer does is moved first.
    if !(words.first() == Some(&"vm") && vm::is_apart(&args[1..])) {
        bottle_vm::relocate().map_err(io::Error::other)?;
    }
    match words.as_slice() {
        ["vm", ..] => return vm::main(&args[1..]),
        ["disk", ..] => disk::main(&args[1..])?,
        ["build", name, ..] => builds::build(name, &args[2..])?,
        ["oci", "pull", reference, name, ..] => builds::pull(reference, name, &args[4..])?,
        _ => return Err(other(USAGE)),
    }
    Ok(ExitCode::SUCCESS)
}

fn other(message: impl Into<String>) -> io::Error {
    io::Error::other(message.into())
}
