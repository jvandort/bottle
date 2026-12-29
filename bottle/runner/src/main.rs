//! bottle-runner: what bottle runs where its machines are, on this machine, or on a runner, over
//! ssh. It wires together the libraries that know machines (bottle-vm), disks (bottle-disk, told here
//! which disks bottle-vm's machines have), disks made by running machines on them (bottle-build),
//! and registries' images (bottle-oci), each group of commands its library's:
//!
//!     bottle-runner vm COMMAND ...            machines: create, start, exec, ls, ...
//!     bottle-runner disk COMMAND ...          disks: create, cp, label, grow, rm, ls, ...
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

/// This program's own failure, not a command's in a machine: as ssh has it, and bottle-vm.
const FAILED: u8 = 255;

const USAGE: &str = "usage: bottle-runner vm COMMAND ... | disk COMMAND ... \
    | build NAME (--parent DISK | --copy DISK) --size GIB [--label K=V]... \
    | oci pull REF NAME --size GIB [--label K=V]...";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let run: Box<dyn FnOnce() -> io::Result<()>> = match words.as_slice() {
        ["build", name, ..] => Box::new(|| builds::build(name, &args[2..])),
        ["oci", "pull", reference, name, ..] => {
            Box::new(|| builds::pull(reference, name, &args[4..]))
        }
        ["disk", ..] => Box::new(|| disk::main(&args[1..])),
        ["vm", ..] => return bottle_vm::vm(args.into_iter().skip(1)),
        // A machine's VM, which bottle-vm starts as this program: its own process.
        ["boot", ..] => return bottle_vm::main(args.into_iter()),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(FAILED);
        }
    };
    // What bottle-vm kept where it no longer does is moved first, as its own commands do.
    match (bottle_vm::relocate().map_err(io::Error::other)).and_then(|()| run()) {
        Ok(()) => ExitCode::SUCCESS,
        // Whoever read it stopped, and says why.
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => ExitCode::from(FAILED),
        Err(e) => {
            eprintln!("bottle-runner: {e}");
            ExitCode::from(FAILED)
        }
    }
}

fn other(message: impl Into<String>) -> io::Error {
    io::Error::other(message.into())
}
