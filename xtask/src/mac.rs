//! The Mac's distribution, built on a Mac: bottle-runner, signed with the hypervisor entitlement.

use std::env;
use std::path::Path;
use std::process::Command;

use super::{
    Profile, agents, cargo, copy, kernel_beside, mke2fs_beside, root, run, same_time, step, target,
};

use super::Result;

/// The Mac's distribution, built on a Mac: what runs the builder, then the kernel, built in it.
pub(super) fn mac_dist(profile: Profile, out: &Path) -> Result<()> {
    mac_runner(profile, out)?;
    kernel_beside(env::consts::ARCH, out)
}

/// The Mac's distribution but its kernel: bottle-runner, and mke2fs, built while cargo builds. What
/// runs the builder, which is given the kernel it boots (see builder.rs).
pub(super) fn mac_runner(profile: Profile, out: &Path) -> Result<()> {
    std::thread::scope(|scope| {
        let mke2fs = scope.spawn(|| mke2fs_beside(profile, "aarch64-apple-darwin", None, out));
        let built = mac_cli(profile, out);
        let mke2fs = mke2fs.join().map_err(|_| "building mke2fs panicked")?;
        built.and(mke2fs)
    })
}

/// The Mac's bottle-runner, the agent built in, signed.
pub(super) fn mac_cli(profile: Profile, out: &Path) -> Result<()> {
    let agent = agents(profile, &[env::consts::ARCH])?.remove(0);
    step("bottle-runner, the agent built in");
    let mut args = vec!["build"];
    args.extend(profile.packages());
    args.extend(profile.cargo_args());
    cargo(&args, &[("BOTTLE_EMBED_AGENT".into(), agent.into())])?;
    let built = target().join(profile.dir()).join("bottle-runner");
    let cli = out.join("bottle-runner");
    if copy(&built, &cli)? {
        step("signing bottle-runner");
        let entitlements = root().join("xtask/hypervisor.entitlements");
        run(Command::new("codesign")
            .args(["--force", "-s", "-", "--entitlements"])
            .arg(&entitlements)
            .arg(&cli))?;
        // Signing changed it: its time says again what it's a copy of (see copy).
        same_time(&built, &cli)?;
    }
    if profile == Profile::Release {
        for program in ["bottle", "curate"] {
            let built = target().join(profile.dir()).join(program);
            let copied = out.join(program);
            if copy(&built, &copied)? {
                // Signed afresh, as stripping it may have left its signature behind.
                step(&format!("signing {program}"));
                run(Command::new("codesign")
                    .args(["--force", "-s", "-"])
                    .arg(&copied))?;
                same_time(&built, &copied)?;
            }
        }
    }
    Ok(())
}
