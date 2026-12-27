//! bottle-runner: what bottle runs where its machines are, on this machine, or on a runner, over
//! ssh. It's machines and disks (bottle-vm, whose commands are this program's), and images on them
//! (bottle-image), whose commands are here (images.rs):
//!
//!     bottle-runner images --json
//!     bottle-runner image build
//!     bottle-runner image rm [IMAGE]...
//!     bottle-runner create NAME --image IMAGE [OPTION]...
//!
//! Only what needs this machine's disks, processes, or network is here. What a bottle's image should
//! have, whether one is stale, and everything of the user's (repos, credentials, threads) is
//! bottle's to know, and it says what to do.

use std::io;
use std::process::ExitCode;

mod images;

/// This program's own failure, not a command's in a machine: as ssh has it, and bottle-vm.
const FAILED: u8 = 255;

const USAGE: &str = "usage: bottle-runner images --json | image build | image rm [IMAGE]... \
    | create NAME --image IMAGE [OPTION]...";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let run: Box<dyn FnOnce() -> io::Result<()>> = match words.as_slice() {
        ["images", "--json"] => Box::new(images::list),
        ["image", "build"] => Box::new(images::build),
        ["image", "rm", ..] => Box::new(|| images::remove(&args[2..])),
        ["images" | "image", ..] => Box::new(|| Err(io::Error::other(USAGE))),
        ["create", name, options @ ..] if options.contains(&"--image") => {
            Box::new(|| images::create(name, &args[2..]))
        }
        _ => return bottle_vm::main(args.into_iter()),
    };
    // What bottle-vm kept where it no longer does is moved first, as its own commands do.
    match (bottle_vm::relocate().map_err(io::Error::other)).and_then(|()| run()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("bottle-runner: {e}");
            ExitCode::from(FAILED)
        }
    }
}
