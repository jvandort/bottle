//! bottle-vm: this machine's machines, libkrun VMs, kept, started and stopped by name (machine), on
//! disks of bottle-disk's (disks), and copied into and out of (copy). It's a library. Its commands
//! are bottle-runner's. Only `boot` is a command line of its own: a machine's VM is a process, which
//! starting a machine makes by running this program again, with arguments only this crate writes and
//! reads. So the program that links it must give boot what it's run with after `boot`.
//! Another machine's machines are its bottle-runner's, there, and whoever reaches it runs that (bottle
//! does, over ssh). Its state is in $BOTTLE_VM_HOME, else ~/.bottle/vm (home), where relocate.rs moves
//! what it kept in ~/.bottle before bottle took that for its own.

mod boot;
pub mod copy;
pub mod disks;
mod libkrun;
pub mod machine;
mod relocate;
mod upkeep;

pub use boot::main as boot;
pub use bottle_agent_client::{Control, Start};
pub use relocate::relocate;

/// How long a VM gets to start answering.
const BOOT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// $BOTTLE_VM_HOME, else ~/.bottle/vm.
pub fn home() -> std::path::PathBuf {
    std::env::var_os("BOTTLE_VM_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
                .join(".bottle/vm")
        })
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
