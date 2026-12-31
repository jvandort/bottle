//! `cargo xtask kernelception`: whether the kernel built from source (see own_kernel.rs) builds
//! itself. In the builder (see builder.rs), for this machine's architecture, the VMs': first on the
//! distribution's kernel, as `cargo xtask kernel` does; then the builder's started again on the
//! kernel that made, which builds it again from nothing (its source downloaded again, xtask
//! compiled again, in a target directory of its own there). It passes if the builder ran the
//! kernel built (uname -r says so) and what that built is the same kernel, byte for byte: the build
//! is reproducible (own_kernel.rs), so a kernel that builds itself makes itself.
//!
//! Both kernels, and their configs, are in $CARGO_TARGET_DIR's kernelception/first and second. On
//! Linux too, where `cargo xtask kernel` builds without the builder: this needs /dev/kvm.

use std::env;
use std::path::Path;

use super::builder::{Builder, output, take_out, work};
use super::own_kernel::{LINUX_RELEASE, own_kernel_out};
use super::{Result, digest, run, step, target};

pub(super) fn kernelception() -> Result<()> {
    let arch = env::consts::ARCH;
    let dir = target().join("kernelception");
    let (first, second) = (dir.join("first"), dir.join("second"));

    step(&format!(
        "kernelception, {arch}: the kernel, built on the distribution's"
    ));
    let builder = Builder::start(None)?;
    let built = build(&builder, arch, &work(), &first);
    builder.stop(built.map(drop))?;

    step(&format!(
        "kernelception, {arch}: the kernel, built on itself"
    ));
    let builder = Builder::start(Some(&first.join("kernel")))?;
    // Its own target directory, empty: built from nothing.
    let again = work().with_file_name("kernelception");
    let built = run(&mut builder.exec(&["rm", "-rf", again.to_str().unwrap()]))
        .and_then(|()| build(&builder, arch, &again, &second));
    let built = match built {
        Ok(release) => builder.stop(Ok(())).map(|()| release)?,
        Err(e) => return builder.stop(Err(e)),
    };
    if built != LINUX_RELEASE {
        return Err(format!(
            "the builder ran {built}, not the kernel built ({LINUX_RELEASE})"
        ));
    }

    let (a, b) = (
        digest(&first.join("kernel"))?,
        digest(&second.join("kernel"))?,
    );
    if a != b {
        return Err(format!(
            "the kernel built on itself isn't the one it was built by: {} is {a}, {} {b}",
            first.display(),
            second.display()
        ));
    }
    eprintln!("xtask: kernelception: {LINUX_RELEASE}, built on itself, built itself ({a})");
    Ok(())
}

/// The kernel for `arch`, built in `builder`, with cargo's builds in `target_dir` there, into
/// `out` here. What kernel it was built on (uname -r).
fn build(builder: &Builder, arch: &str, target_dir: &Path, out: &Path) -> Result<String> {
    let uname = output(builder.exec(&["uname", "-rv"]))?;
    let uname = String::from_utf8_lossy(&uname).trim().to_string();
    step(&format!("in the builder, on {uname}"));
    builder.xtask_in(target_dir, &format!("kernel --arch {arch}"))?;
    take_out(builder, &own_kernel_out(target_dir, arch), out)?;
    Ok(uname.split(' ').next().unwrap_or_default().to_string())
}
