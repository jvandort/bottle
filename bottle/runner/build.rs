//! On Linux with glibc, libkrun (in bottle-vm) loads libkrunfw, the kernel, beside this program,
//! where the distribution has it. bottle-vm's own build can't say so for a program that links it.

use std::env;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux")
        && env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu")
    {
        println!("cargo::rustc-link-arg-bins=-Wl,-rpath,$ORIGIN");
    }
}
