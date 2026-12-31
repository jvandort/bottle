//! `cargo xtask kernel`: the kernel bottle's VMs could boot, built from source, apart from the
//! distribution (which boots libkrunfw's, see kernel.rs): Linux's long-term release pinned below,
//! downloaded and checked, configured from nothing (allnoconfig) with xtask/kernel's fragments,
//! common.config and the architecture's, and built for each architecture asked for, the VMs', by
//! Linux's own make: an arm64 Image, or an x86_64 vmlinux, stripped, the ELF libkrun loads.
//!
//! On Linux, built here, for another architecture with Debian's cross gcc (gcc-x86-64-linux-gnu,
//! say), as a distribution's C is; it takes make, flex, bison, bc and, for x86_64, libelf's headers.
//! On a Mac, built so in the builder (see builder.rs). Each architecture's kernel, and the .config
//! it was built with, are in $CARGO_TARGET_DIR's linux/ARCH (see own_kernel_out); its build in
//! linux/build-RELEASE-ARCH, kept, so the next build builds only what's changed. Another release
//! builds in a directory of its own, since what one release generated there breaks another's build.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::{Result, builder, copy, fetch, root, run, step, target};

/// Linux's release the kernel's built from: where it is, and its sha256 (kernel.org's
/// sha256sums.asc).
const LINUX: (&str, &str) = (
    "https://cdn.kernel.org/pub/linux/kernel/v7.x/linux-7.4.tar.xz",
    "59e4a4492710120c2bbbb4308a230137d40e5c3addfda656ef443153f02c5db6",
);
/// The directory its tarball unpacks into.
const LINUX_DIR: &str = "linux-7.4";
/// What the kernel built from it says it is (uname -r).
pub(super) const LINUX_RELEASE: &str = "7.4.0";
/// When the kernel says it was built: Linux's release's date, whenever it was.
const BUILD_TIMESTAMP: &str = "2026-12-20";
/// The architectures it's built for: the VMs'.
pub(super) const ARCHES: [&str; 2] = ["aarch64", "x86_64"];

pub(super) fn parse_kernel(args: &[String]) -> Result<Vec<String>> {
    let mut arches = vec![];
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--arch" => arches.push(args.next().ok_or("--arch needs a value")?.clone()),
            _ => return Err(format!("unknown option {arg}")),
        }
    }
    if let Some(arch) = arches.iter().find(|a| !ARCHES.contains(&a.as_str())) {
        return Err(format!(
            "no kernel for {arch}: one of {}",
            ARCHES.join(", ")
        ));
    }
    // By default, this machine's own architecture's.
    if arches.is_empty() {
        arches.push(env::consts::ARCH.into());
    }
    arches.dedup();
    Ok(arches)
}

/// Where `arch`'s kernel and its .config go, in `target_dir`.
pub(super) fn own_kernel_out(target_dir: &Path, arch: &str) -> PathBuf {
    target_dir.join("linux").join(arch)
}

/// The kernel for `arch`, a distribution's: built (see own_kernels) unless the one in its
/// own_kernel_out was built from what it would be (INPUTS there says).
pub(super) fn own_kernel_for(arch: &str) -> Result<PathBuf> {
    let out = own_kernel_out(&target(), arch);
    let kernel = out.join("kernel");
    let built = fs::read_to_string(out.join(INPUTS)).ok();
    if !kernel.exists() || built != Some(inputs(arch)?) {
        own_kernels(&[arch.to_string()])?;
    }
    Ok(kernel)
}

/// Beside a kernel built: a hash of what it was built from (see inputs).
const INPUTS: &str = ".inputs";

/// A hash of what `arch`'s kernel is built from: Linux's release, the config's fragments, and
/// what the build's told of itself, which this file says, all of it. Not the gcc that builds it,
/// which is the builder's on a Mac, where this is also checked.
fn inputs(arch: &str) -> Result<String> {
    use sha2::Digest;
    let mut hash = sha2::Sha256::new();
    hash.update(format!("{LINUX:?} {BUILD_TIMESTAMP}\n"));
    for name in [
        "kernel/common.config".to_string(),
        format!("kernel/{arch}.config"),
        "src/own_kernel.rs".into(),
    ] {
        let path = root().join("xtask").join(&name);
        hash.update(fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?);
    }
    Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// The kernel for each of `arches`, into own_kernel_out: built here on Linux, in the builder on a
/// Mac.
pub(super) fn own_kernels(arches: &[String]) -> Result<()> {
    let outs: Vec<PathBuf> = arches
        .iter()
        .map(|arch| own_kernel_out(&target(), arch))
        .collect();
    match cfg!(target_os = "macos") {
        true => builder::kernels(arches, &outs)?,
        false => {
            let source = linux_source(&target().join("linux"))?;
            for (arch, out) in arches.iter().zip(&outs) {
                own_kernel(&source, arch, out)?;
            }
        }
    }
    for out in &outs {
        eprintln!("xtask: {}", out.join("kernel").display());
    }
    Ok(())
}

/// Linux's source, unpacked into `cache` if it isn't there.
pub(super) fn linux_source(cache: &Path) -> Result<PathBuf> {
    // One unpacking at a time: a Linux dist builds each architecture's kernel on a thread.
    static UNPACKING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _unpacking = UNPACKING.lock().unwrap_or_else(|e| e.into_inner());
    let source = cache.join(LINUX_DIR);
    if !source.exists() {
        fs::create_dir_all(cache).map_err(|e| format!("{}: {e}", cache.display()))?;
        step(&format!("Linux's source, {LINUX_DIR}"));
        let tarball = fetch(cache, LINUX)?;
        // Into a directory of its own first: a tarball half unpacked isn't the source.
        let partial = cache.join(format!("{LINUX_DIR}.partial"));
        let _ = fs::remove_dir_all(&partial);
        fs::create_dir_all(&partial).map_err(|e| format!("{}: {e}", partial.display()))?;
        run(Command::new("tar")
            .arg("-xJf")
            .arg(&tarball)
            .arg("-C")
            .arg(&partial))?;
        fs::rename(partial.join(LINUX_DIR), &source).map_err(|e| e.to_string())?;
        let _ = fs::remove_dir_all(&partial);
        let _ = fs::remove_file(&tarball);
    }
    Ok(source)
}

/// The kernel for `arch`, built from `source`, and its .config, into `out`.
fn own_kernel(source: &Path, arch: &str, out: &Path) -> Result<()> {
    step(&format!("the kernel for {arch}, {LINUX_DIR}"));
    let build = source.with_file_name(format!("build-{LINUX_RELEASE}-{arch}"));
    build_kernel(source, arch, &fragments(arch)?, &build, out)?;
    fs::write(out.join(INPUTS), inputs(arch)?).map_err(|e| e.to_string())
}

/// xtask/kernel's fragments for `arch`, common.config and the architecture's, as one.
pub(super) fn fragments(arch: &str) -> Result<String> {
    let fragments = root().join("xtask/kernel");
    let mut wanted = String::new();
    for name in ["common.config".to_string(), format!("{arch}.config")] {
        let path = fragments.join(&name);
        wanted += &fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(wanted)
}

/// The kernel for `arch`, built from `source` in `build`, configured with `wanted`, a config
/// fragment, and its .config, into `out`.
pub(super) fn build_kernel(
    source: &Path,
    arch: &str,
    wanted: &str,
    build: &Path,
    out: &Path,
) -> Result<()> {
    fs::create_dir_all(build).map_err(|e| format!("{}: {e}", build.display()))?;
    let fragment = build.join("fragment.config");
    fs::write(&fragment, wanted).map_err(|e| e.to_string())?;

    let (linux_arch, image) = match arch {
        "aarch64" => ("arm64", "arch/arm64/boot/Image"),
        _ => ("x86_64", "vmlinux"),
    };
    let cross = format!("{arch}-linux-gnu-");
    let make = |targets: &[&str]| {
        let mut command = Command::new("make");
        command
            .arg("-C")
            .arg(source)
            .arg(format!("O={}", build.display()))
            .arg(format!("ARCH={linux_arch}"))
            .arg(format!(
                "-j{}",
                std::thread::available_parallelism().map_or(4, |n| n.get())
            ))
            .args(targets)
            // Reproducible: what the kernel says of its build is the same whoever built it, where
            // and when, and however often (see kernelception.rs).
            .env("KBUILD_BUILD_TIMESTAMP", BUILD_TIMESTAMP)
            .env("KBUILD_BUILD_USER", "bottle")
            .env("KBUILD_BUILD_HOST", "bottle")
            .env("KBUILD_BUILD_VERSION", "1");
        if arch != env::consts::ARCH {
            command.arg(format!("CROSS_COMPILE={cross}"));
        }
        command
    };
    run(make(&["allnoconfig"]).env("KCONFIG_ALLCONFIG", &fragment))?;
    let config = fs::read_to_string(build.join(".config")).map_err(|e| e.to_string())?;
    let dropped = dropped(wanted, &config);
    if !dropped.is_empty() {
        return Err(format!(
            "the kernel's config for {arch} hasn't what xtask/kernel asks for (unmet \
             dependencies?): {}",
            dropped.join(", ")
        ));
    }
    let target = image.rsplit('/').next().unwrap();
    run(&mut make(&[target]))?;

    fs::create_dir_all(out).map_err(|e| format!("{}: {e}", out.display()))?;
    let kernel = out.join("kernel");
    match arch {
        // Its symbols aren't loaded: the ELF libkrun loads is its segments.
        "x86_64" => {
            let strip = match arch != env::consts::ARCH {
                true => format!("{cross}strip"),
                false => "strip".into(),
            };
            let _ = fs::remove_file(&kernel);
            run(Command::new(strip)
                .arg("-o")
                .arg(&kernel)
                .arg(build.join(image)))?;
        }
        _ => {
            copy(&build.join(image), &kernel)?;
        }
    }
    copy(&build.join(".config"), &out.join("config")).map(drop)
}

/// What `wanted`, a config fragment, sets that `config`, the .config made from it, hasn't: each
/// option it sets to a value that doesn't have it, and each it leaves unset that's set.
fn dropped(wanted: &str, config: &str) -> Vec<String> {
    let set: std::collections::HashMap<&str, &str> = config
        .lines()
        .filter_map(|line| line.strip_prefix("CONFIG_")?.split_once('='))
        .collect();
    let mut dropped = vec![];
    for line in wanted.lines().map(str::trim) {
        if let Some((name, value)) = line.strip_prefix("CONFIG_").and_then(|l| l.split_once('=')) {
            if set.get(name) != Some(&value) {
                dropped.push(format!("CONFIG_{name}={value}"));
            }
        } else if let Some(name) = line
            .strip_prefix("# CONFIG_")
            .and_then(|l| l.strip_suffix(" is not set"))
            && set.contains_key(name)
        {
            dropped.push(format!("CONFIG_{name} unset"));
        }
    }
    dropped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_config_lacks_of_its_fragment_is_dropped() {
        let wanted = "# a comment\nCONFIG_A=y\nCONFIG_B=y\n# CONFIG_C is not set\n\
                      # CONFIG_D is not set\nCONFIG_E=\"x\"\n";
        let config = "CONFIG_A=y\n# CONFIG_B is not set\nCONFIG_C=y\nCONFIG_E=\"x\"\n";
        assert_eq!(dropped(wanted, config), ["CONFIG_B=y", "CONFIG_C unset"]);
    }

    #[test]
    fn the_fragments_are_each_architecture_s() {
        let fragments = root().join("xtask/kernel");
        assert!(fragments.join("common.config").exists());
        for arch in ARCHES {
            assert!(fragments.join(format!("{arch}.config")).exists(), "{arch}");
        }
    }

    #[test]
    fn a_kernel_is_this_machine_s_by_default() {
        assert_eq!(parse_kernel(&[]).unwrap(), [env::consts::ARCH]);
        let args = ["--arch", "x86_64", "--arch", "aarch64"].map(String::from);
        assert_eq!(parse_kernel(&args).unwrap(), ["x86_64", "aarch64"]);
        assert!(parse_kernel(&["--arch".into(), "riscv64".into()]).is_err());
    }
}
