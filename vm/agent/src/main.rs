//! bottle-agent: runs commands for the host, listening on a vsock port in a VM (--vsock PORT), or
//! on a unix socket (--unix PATH) to try it out of one. As `bottle-agent init` it first stacks the
//! bottle's disks into its root and moves into it (see init.rs). As `bottle-agent unpack`, run
//! through it, it extracts a tar into the bottle (see unpack.rs).
//!
//! In a VM it's the init the kernel starts, as /init.krun (where libkrun's own init would be):
//! then it mounts what an init mounts before anything, and powers the VM off when it's done,
//! rather than exit, which would panic the kernel.
//!
//! Linux only, as the VM is: elsewhere (a Mac's `cargo test --workspace`) it builds, to say so.

use std::process::ExitCode;

#[cfg(target_os = "linux")]
use bottle_agent::init;
#[cfg(target_os = "linux")]
use bottle_agent::reaper::Reaper;
#[cfg(target_os = "linux")]
use bottle_agent::socket::Listener;

#[cfg(target_os = "linux")]
fn main() -> ExitCode {
    let booted = std::env::args()
        .next()
        .is_some_and(|a| a.ends_with("init.krun"));
    if booted {
        bottle_agent::BOOTED.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Err(e) = init::early() {
            bottle_agent::say!("bottle-agent: {e}");
            bottle_agent::end(1);
        }
    }
    let code = run();
    if booted {
        bottle_agent::end(1);
    }
    code
}

#[cfg(target_os = "linux")]
fn run() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    // Booted with none: they're in the first root (see bottle_agent_proto::init::ARGS).
    if args.is_empty() && bottle_agent::BOOTED.load(std::sync::atomic::Ordering::Relaxed) {
        let path = bottle_agent_proto::init::ARGS;
        let given = std::fs::read(path)
            .map_err(|e| e.to_string())
            .and_then(|json| serde_json::from_slice(&json).map_err(|e| e.to_string()));
        match given {
            Ok(given) => args = given,
            Err(e) => {
                bottle_agent::say!("bottle-agent: {path}: {e}");
                return ExitCode::FAILURE;
            }
        }
    }
    if args.first().map(String::as_str) == Some("unpack") {
        return match bottle_agent::unpack::main(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                bottle_agent::say!("bottle-agent unpack: {e}");
                ExitCode::FAILURE
            }
        };
    }
    let mut upper = None;
    if args.first().map(String::as_str) == Some("init") {
        args.remove(0);
        let stack = match init::parse(&mut args) {
            Ok(stack) => stack,
            Err(e) => {
                bottle_agent::say!("bottle-agent init: {e}");
                return usage();
            }
        };
        match init::stack(&stack) {
            Ok(disk) => upper = Some(disk),
            Err(e) => {
                bottle_agent::say!("bottle-agent init: {e}");
                return ExitCode::FAILURE;
            }
        }
        // The VM's own processes, kept usable whatever else runs out of memory, now that the
        // bottle's root and its cgroups are mounted.
        if bottle_agent::BOOTED.load(std::sync::atomic::Ordering::Relaxed) {
            bottle_agent::memory::keep();
        }
    }
    let listener = match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["--vsock", port] => match port.parse() {
            Ok(port) => Listener::vsock(port),
            Err(_) => return usage(),
        },
        ["--unix", path] => Listener::unix(path.as_ref()),
        _ => return usage(),
    };
    let listener = match listener {
        Ok(listener) => listener,
        Err(e) => {
            bottle_agent::say!("bottle-agent: listening: {e}");
            return ExitCode::FAILURE;
        }
    };
    // Not PID 1 (out of a VM): orphans of the commands run are still this process's to reap.
    if !rustix::process::getpid().is_init() {
        let _ = rustix::process::set_child_subreaper(Some(rustix::process::getpid()));
    }
    match bottle_agent::serve(listener, Reaper::start(), upper) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            bottle_agent::say!("bottle-agent: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(target_os = "linux")]
fn usage() -> ExitCode {
    eprintln!(
        "usage: bottle-agent [init [--lower DISK]... --upper DISK [--hostname NAME] [--config FILE]]"
    );
    eprintln!("                    --vsock PORT | --unix PATH");
    eprintln!("       bottle-agent unpack DIR [--oci]");
    ExitCode::from(2)
}

#[cfg(not(target_os = "linux"))]
fn main() -> ExitCode {
    eprintln!("bottle-agent: runs in a bottle's VM, on Linux only");
    ExitCode::FAILURE
}
