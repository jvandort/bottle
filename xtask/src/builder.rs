//! Linux's distribution, built on a Mac: in a Linux VM of this Mac's bottle-cli.
//!
//! First this Mac's own distribution (target/dist), whose bottle-cli then builds the builder, an
//! image of Debian with what `cargo xtask dist` takes on Linux to build for both of Linux's
//! targets (the `cc` and `rust` features, as a bottle's are installed, and what this repo's own
//! feature, .folio/feature, says its build needs: the C toolchains, the VM's own and a cross one for
//! the other architecture, and Rust's musl targets), and runs it as a machine, this repo
//! read-only at /src. There one `cargo xtask dist --target TRIPLE...` builds the distributions
//! asked for, by one cargo, and each comes out as a tar, over exec, into its directory here.
//!
//! The builder's machines and images are bottle-cli's in their own home, target/builder, apart from
//! bottle's: the machine is kept, stopped, between builds, its disk with cargo's builds and
//! xtask's downloads (WORK), so the next build builds only what's changed. An image built from
//! other scripts is a new machine, as is one with other memory or CPUs: $BOTTLE_BUILDER_MEM (MiB,
//! default MEM_MIB) and $BOTTLE_BUILDER_CPUS (default, all of this Mac's), to find what builds
//! best. Cargo's home, its crates and git checkouts (CARGO), is this Mac's target/builder/cargo,
//! mounted, writable, so a new machine fetches none of them again; its builds stay on the
//! machine's disk, where rustc writes them over twice as fast as over the mount (measured: from
//! nothing, 28 s against 65; after a change, 3 s against 4). Its network is
//! direct (--net-direct): it's this repo's build, fetching crates and what xtask downloads, as on a
//! Mac.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use bottle_formats::recipe::{Mount, Recipe, Step};
use sha2::{Digest, Sha256};

use crate::{Profile, Result, mac_dist, out_of, root, run, step, target};

/// The builder's distribution of Debian.
const DEBIAN: &str = "debian:trixie-slim";
/// Where the repo is in the builder.
const SOURCE: &str = "/src";
/// Where the builder keeps cargo's builds and the distributions it makes, on its own disk.
const WORK: &str = "/var/cache/bottle-dist";
/// Where the builder's cargo home is: this Mac's target/builder/cargo, mounted.
const CARGO: &str = "/var/cache/bottle-cargo";
/// The builder's memory, by default: rustc's, building libkrun, for both targets at once (killed
/// with 2048 MiB, from nothing; 3072 builds).
const MEM_MIB: &str = "4096";

/// Linux's distributions, each target's into its directory, built in the builder, as `profile`
/// has them. The builder's run by this Mac's dev distribution, whichever: it's quick to build.
pub fn dist(profile: Profile, dists: &[(String, PathBuf)]) -> Result<()> {
    let mac = root().join("target/dist");
    mac_dist(Profile::Dev, &mac)?;
    let cli = mac.join("bottle-cli");
    // Its own home, so its images are in its own default store.
    let home = target().join("builder");
    let bottle_cli = |args: &[&str]| {
        let mut command = Command::new(&cli);
        command.args(args).env("BOTTLE_HOME", &home);
        command
    };

    step(&format!("the builder, {DEBIAN} with what builds for Linux"));
    let debian = last_line(bottle_cli(&["image", "pull", DEBIAN, "--net-direct"]))?;
    let recipe = recipe(stem(&debian)?)?;
    let file = home.join("builder.json");
    fs::write(&file, serde_json::to_string_pretty(&recipe).unwrap()).map_err(|e| e.to_string())?;
    let image = last_line(bottle_cli(&[
        "image",
        "build",
        file.to_str().unwrap(),
        "--net-direct",
    ]))?;

    // A machine per image, memory and CPUs: one of others is new, and the old one goes (and any
    // from when there was a builder per architecture).
    let mem = env::var("BOTTLE_BUILDER_MEM").unwrap_or_else(|_| MEM_MIB.into());
    let cpus = env::var("BOTTLE_BUILDER_CPUS").unwrap_or_else(|_| {
        std::thread::available_parallelism()
            .map_or(4, |n| n.get())
            .to_string()
    });
    // (-cargo: one with cargo's home mounted, not one from before it was.)
    let machine = format!("builder-{}-{mem}m-{cpus}c-cargo", &stem(&image)?[..12]);
    let listed: Vec<bottle_formats::listing::Machine> =
        serde_json::from_slice(&output(bottle_cli(&["ls", "--json"]))?)
            .map_err(|e| format!("bottle-cli ls: {e}"))?;
    let machines: Vec<&str> = listed.iter().map(|m| m.name.as_str()).collect();
    for old in machines
        .iter()
        .filter(|name| name.starts_with("builder-") && **name != machine)
    {
        run(&mut bottle_cli(&["delete", old, "-f"]))?;
    }
    if !machines.contains(&machine.as_str()) {
        let source = format!("{}:{SOURCE}:ro", root().display());
        let cargo = home.join("cargo");
        fs::create_dir_all(&cargo).map_err(|e| format!("{}: {e}", cargo.display()))?;
        let cargo = format!("{}:{CARGO}:rw", cargo.display());
        run(&mut bottle_cli(&[
            "create", &machine, "--image", &image, "--cpus", &cpus, "--mem", &mem, "-v", &source,
            "-v", &cargo,
        ]))?;
    }
    run(&mut bottle_cli(&["start", &machine, "--net-direct"]))?;
    let built = build_in(profile, &bottle_cli, &machine, dists);
    let stopped = run(&mut bottle_cli(&["stop", &machine]));
    built.and(stopped)?;
    // The stages the builder's machine isn't made of.
    run(&mut bottle_cli(&["gc", &image]))
}

/// One `cargo xtask dist` in the builder, for every target of `dists`; each distribution, out of
/// it, into its directory.
fn build_in(
    profile: Profile,
    bottle_cli: &dyn Fn(&[&str]) -> Command,
    machine: &str,
    dists: &[(String, PathBuf)],
) -> Result<()> {
    let triples: Vec<&str> = dists.iter().map(|(t, _)| t.as_str()).collect();
    step(&format!("{}' dists, in the builder", triples.join(", ")));
    let work = Path::new(WORK).join("target");
    let target_dir = format!("CARGO_TARGET_DIR={}", work.display());
    let cargo_home = format!("CARGO_HOME={CARGO}");
    let exec = |argv: &[&str]| {
        let mut args = vec![
            "exec",
            machine,
            "-w",
            SOURCE,
            "-e",
            &target_dir,
            "-e",
            &cargo_home,
            "--",
        ];
        args.extend_from_slice(argv);
        bottle_cli(&args)
    };
    let targets: String = triples.iter().map(|t| format!(" --target {t}")).collect();
    // Its progress on stderr: stdout is the tars, after.
    run(exec(&[
        "sh",
        "-c",
        &format!("cargo xtask dist{}{targets} 1>&2", profile.flag()),
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::null()))?;
    // Where that put each: as this Mac's xtask would, the VM's architecture being this Mac's.
    let vm = format!("{}-unknown-linux-musl", env::consts::ARCH);
    for (triple, out) in dists {
        let there = out_of(triple, &vm, &profile.dists(&work));
        take_out(&exec, &there, out)?;
    }
    Ok(())
}

/// The distribution at `there`, in the builder, into `out`, replacing what was there.
fn take_out(exec: &dyn Fn(&[&str]) -> Command, there: &Path, out: &Path) -> Result<()> {
    // Replaced whole: what an older one had is gone.
    let _ = fs::remove_dir_all(out);
    fs::create_dir_all(out).map_err(|e| format!("{}: {e}", out.display()))?;
    let mut tar = exec(&["tar", "-C", there.to_str().unwrap(), "-c", "."])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut extract = Command::new("tar");
    extract
        .arg("-x")
        .arg("-C")
        .arg(out)
        .stdin(tar.stdout.take().unwrap());
    let extracted = run(&mut extract);
    let status = tar.wait().map_err(|e| e.to_string())?;
    extracted?;
    if !status.success() {
        return Err(format!(
            "taking {} out of the builder failed ({status})",
            there.display()
        ));
    }
    Ok(())
}

/// The builder's recipe, on Debian's stage `debian`, for building for both of Linux's targets
/// (the repo's feature's rust targets): the `cc` and `rust` features as bottle installs features, their packages and the repo's
/// own feature's (what a bottle made for this repo builds Linux's distributions with) in one apt
/// step, then cc's and rust's install scripts (each's directory mounted, read-only, where it runs),
/// rust's with the targets the repo's feature asks it for. Labelled with a hash of all of that, so
/// other scripts make another stage.
///
/// The repo's feature is read from the working tree, as the build is: a bottle reads it from the
/// commit it starts at instead (folio/src/features/repo.rs).
fn recipe(debian: &str) -> Result<Recipe> {
    // folio's features, borrowed: the same cc and rust a bottle gets.
    let features = root().join("folio/features");
    let user: BTreeMap<String, String> = [
        ("_REMOTE_USER", "root"),
        ("_REMOTE_USER_HOME", "/root"),
        ("HOME", "/root"),
        ("DEBIAN_FRONTEND", "noninteractive"),
    ]
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .into();
    let repo = read_json(&root().join(".folio/feature/devcontainer-feature.json"))?;
    let musl = repo["dependsOn"]["rust"]["targets"]
        .as_str()
        .ok_or(".folio/feature: dependsOn names no rust targets for the builder to build")?
        .to_string();
    let rust: BTreeMap<String, String> = [
        ("TOOLCHAIN", "stable"),
        ("COMPONENTS", ""),
        ("TARGETS", musl.as_str()),
    ]
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .into();
    // What the features install with apt (their customizations.bottle.apt's packages), and the
    // toolchain, first and in one step, as bottle installs features'.
    let mut packages = vec![];
    for feature in ["cc", "rust"] {
        let spec = read_json(&features.join(feature).join("devcontainer-feature.json"))?;
        packages.extend(strings(
            &spec["customizations"]["bottle"]["apt"]["packages"],
        ));
    }
    let apt = &repo["customizations"]["bottle"]["apt"];
    packages.extend(strings(&apt["packages"]));
    let toolchain = toolchain(&strings(&apt["architectures"]), &packages);
    let mut inputs = Sha256::new();
    inputs.update(&toolchain);
    inputs.update(&musl);
    let mut steps = vec![Step::Run {
        run: vec!["/bin/sh".into(), "-c".into(), toolchain],
        env: user.clone(),
        cwd: None,
    }];
    for (feature, options) in [("cc", BTreeMap::new()), ("rust", rust)] {
        // A feature needn't have one, as bottle has it.
        let Ok(script) = fs::read(features.join(feature).join("install.sh")) else {
            continue;
        };
        inputs.update(&script);
        let env = user.clone().into_iter().chain(options).collect();
        steps.push(Step::Run {
            run: vec!["/bin/sh".into(), "./install.sh".into()],
            env,
            cwd: Some(format!("/run/features/{feature}")),
        });
    }
    // What the rust feature's devcontainer-feature.json gives every command.
    steps.push(Step::Env {
        env: BTreeMap::from([("RUSTUP_HOME".into(), "/usr/local/rustup".into())]),
    });
    let hash: String = inputs
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Ok(Recipe {
        from: Some(debian.into()),
        mount: Some(Mount {
            source: features,
            target: "/run/features".into(),
        }),
        steps,
        labels: BTreeMap::from([("bottle.builder".into(), hash)]),
        ..Recipe::default()
    })
}

/// The shell that adds `architectures` and installs `packages`, as bottle's apt step does.
fn toolchain(architectures: &[String], packages: &[String]) -> String {
    let architectures: String = architectures
        .iter()
        .map(|a| format!("dpkg --add-architecture {a}\n"))
        .collect();
    format!(
        "set -e\n{architectures}apt-get update\napt-get install -y --no-install-recommends {}\nrm -rf /var/lib/apt/lists/*\n",
        packages.join(" ")
    )
}

fn read_json(path: &Path) -> Result<serde_json::Value> {
    serde_json::from_slice(&fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?)
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// A JSON list's strings, or none.
fn strings(list: &serde_json::Value) -> Vec<String> {
    list.as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p.as_str())
        .map(String::from)
        .collect()
}

/// A stage's name, from its disk's path.
fn stem(disk: &str) -> Result<&str> {
    Path::new(disk)
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| format!("not a stage's disk: {disk}"))
}

/// What `command` prints, its progress on stderr; it must succeed.
fn output(mut command: Command) -> Result<Vec<u8>> {
    let done = command
        .stderr(Stdio::inherit())
        .output()
        .map_err(|e| format!("{:?}: {e}", command.get_program()))?;
    if !done.status.success() {
        return Err(format!(
            "{:?} failed ({})",
            command.get_program(),
            done.status
        ));
    }
    Ok(done.stdout)
}

/// The last line `command` prints: the disk of the stage a pull or a build made.
fn last_line(command: Command) -> Result<String> {
    let printed = String::from_utf8_lossy(&output(command)?).to_string();
    printed
        .lines()
        .last()
        .map(|line| line.trim().to_string())
        .ok_or_else(|| "no stage made".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_builder_installs_the_features_packages_and_the_toolchain_then_runs_their_scripts() {
        let recipe = recipe("debian-stage").unwrap();
        assert_eq!(recipe.from.as_deref(), Some("debian-stage"));
        let run = |i: usize| match &recipe.steps[i] {
            Step::Run { run, env, cwd } => (run.clone(), env.clone(), cwd.clone()),
            Step::Env { .. } => panic!("step {i} sets variables"),
        };
        let script = run(0).0[2].clone();
        // cc's and rust's own, from their devcontainer-feature.json, with the toolchain's.
        for package in ["gcc", "libc6-dev", "curl", "musl-tools"] {
            assert!(
                script.contains(&format!(" {package}")),
                "{package} in {script}"
            );
        }
        assert_eq!(script.matches("apt-get update").count(), 1);
        // The repo's own feature's architectures, before apt reads its lists.
        let at = |said: &str| {
            script
                .find(said)
                .unwrap_or_else(|| panic!("{said} in {script}"))
        };
        assert!(at("dpkg --add-architecture amd64") < at("apt-get update"));
        // The other architecture's cross toolchain.
        let other = match env::consts::ARCH {
            "x86_64" => "musl-dev:arm64",
            _ => "musl-dev:amd64",
        };
        assert!(script.contains(other), "{other} in {script}");
        assert_eq!(run(1).2.as_deref(), Some("/run/features/cc"));
        let (_, env, cwd) = run(2);
        assert_eq!(cwd.as_deref(), Some("/run/features/rust"));
        assert_eq!(
            env["TARGETS"],
            "aarch64-unknown-linux-musl,x86_64-unknown-linux-musl"
        );
        assert_eq!(env["_REMOTE_USER"], "root");
        assert_eq!(
            recipe.steps[3],
            Step::Env {
                env: BTreeMap::from([("RUSTUP_HOME".into(), "/usr/local/rustup".into())])
            }
        );
    }

    #[test]
    fn a_stage_is_named_by_its_disk() {
        assert_eq!(stem("/s/stages/abc123.ext4").unwrap(), "abc123");
    }
}
