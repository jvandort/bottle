//! bottle-vm's command line alone, as its own tests run it. What bottle ships has it in
//! bottle-runner (bottle/runner), with images.

fn main() -> std::process::ExitCode {
    bottle_vm::main(std::env::args().skip(1))
}
