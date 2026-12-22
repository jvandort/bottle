//! Stand-ins for the programs bottle runs, for bottle's tests: bottle-vm, curl, ssh and
//! macOS's `security`. One program, which is the one it's run as: a test links it under each name.

use std::process::ExitCode;

mod bottle_vm;
mod curl;
mod security;
mod ssh;

fn main() -> ExitCode {
    let mut args = std::env::args();
    let program = args.next().unwrap_or_default();
    let name = std::path::Path::new(&program)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let args: Vec<String> = args.collect();
    match name.as_str() {
        "bottle-vm" => bottle_vm::main(args),
        "curl" => curl::main(args),
        "ssh" => ssh::main(args),
        "security" => security::main(args),
        _ => {
            eprintln!("bottle-standin: run as bottle-vm, curl, ssh or security, not {name}");
            ExitCode::from(2)
        }
    }
}
