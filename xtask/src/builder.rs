//! Linux's distribution, built on a Mac: in a Linux VM of this Mac's bottle-runner. (And the
//! kernel built from source, see own_kernel.rs, on a Mac or, booting it, on either:
//! kernelception.rs.)
//!
//! First this Mac's own distribution (target/dist), whose bottle-runner then builds the builder (as
//! bottle has it build images), an image of Debian with what `cargo xtask dist` takes on Linux to build for both of Linux's
//! targets (the `cc` and `rust` features, as a bottle's are installed, and what this repo's own
//! feature, .bottle/feature, says its build needs: the C toolchains, the VM's own and a cross one for
//! the other architecture, and Rust's musl targets), and runs it as a machine, this repo
//! read-only at /src. There one `cargo xtask dist --target TRIPLE...` builds the distributions
//! asked for, by one cargo, and each comes out as a tar, over exec, into its directory here.
//!
//! The builder's machines and disks are in a bottle-vm home of their own, target/builder, apart from
//! bottle's: Debian pulled onto a disk, the builder's disk built on that, named by a hash of what
//! built it, and the machine's own disk on that. The machine is kept, stopped, between builds, its
//! disk with cargo's builds and xtask's downloads (WORK), so the next build builds only what's
//! changed. A builder built from other scripts is a new machine, as is one with other memory or
//! CPUs: $BOTTLE_BUILDER_MEM (MiB,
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

use bottle_formats::image::{Build, Context, Network, Step};
use bottle_formats::listing::Disk;
use bottle_formats::pack::pack;
use sha2::{Digest, Sha256};

use crate::kernel::bootstrap_kernel;
use crate::own_kernel::own_kernel_out;
use crate::{Profile, Result, host, linux_dists, mac_runner, out_of, root, run, step, target};

/// The builder's distribution of Debian.
const DEBIAN: &str = "debian:trixie-slim";
/// Where the repo is in the builder.
const SOURCE: &str = "/src";
/// bottle's features the builder has.
const FEATURES_IN: [&str; 2] = ["cc", "rust"];
/// Where they are in its build.
const FEATURES: &str = "/run/features";
/// Where the builder keeps cargo's builds and the distributions it makes, on its own disk.
const WORK: &str = "/var/cache/bottle-dist";
/// Where the builder's cargo home is: this Mac's target/builder/cargo, mounted.
const CARGO: &str = "/var/cache/bottle-cargo";
/// How big the builder's disks can grow, in GiB: Debian's, the builder's, and its machine's own.
const GIB: &str = "64";
/// The environment of every command in the builder, but for its image's (Debian's PATH): what the
/// rust feature's devcontainer-feature.json gives every command.
const ENV: [(&str, &str); 1] = [("RUSTUP_HOME", "/usr/local/rustup")];
/// The builder's memory, by default: rustc's, building libkrun, for both targets at once (killed
/// with 2048 MiB, from nothing; 3072 builds).
const MEM_MIB: &str = "4096";

/// This Mac's bottle-runner, with a home of its own.
struct Runner {
    cli: PathBuf,
    home: PathBuf,
}

impl Runner {
    fn run(&self, args: &[&str]) -> Command {
        let mut command = Command::new(&self.cli);
        command.args(args).env("BOTTLE_VM_HOME", &self.home);
        command
    }

    /// Disk `name` made on `parent` by `build`, `tar` being its context, what its steps say on
    /// stderr.
    fn build(&self, name: &str, parent: &str, build: &Build, tar: &[u8]) -> Result<()> {
        let failed = |e: std::io::Error| format!("bottle-runner build: {e}");
        let mut child = self
            .run(&["build", name, "--parent", parent, "--size", GIB])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(failed)?;
        // Open till it's done: closed, it stops. If it's stopped already, it says why.
        let stdin = child.stdin.take().unwrap();
        let _ = build.write(tar, &stdin);
        let done = child.wait_with_output().map_err(failed)?;
        drop(stdin);
        if !done.status.success() {
            return Err(format!("bottle-runner build failed ({})", done.status));
        }
        Ok(())
    }

    /// Its disks.
    fn disks(&self) -> Result<Vec<Disk>> {
        serde_json::from_slice(&output(self.run(&["disk", "ls", "--json"]))?)
            .map_err(|e| format!("bottle-runner disk ls: {e}"))
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Linux's distributions, each target's into its directory, built in the builder, as `profile`
/// has them.
pub fn dist(profile: Profile, dists: &[(String, PathBuf)]) -> Result<()> {
    let builder = Builder::start(None)?;
    let built = build_in(profile, &builder, dists);
    builder.stop(built)
}

/// The kernel for each of `arches`, built from source in the builder (see own_kernel.rs), each into
/// its directory here, `outs`.
pub fn kernels(arches: &[String], outs: &[PathBuf]) -> Result<()> {
    let builder = Builder::start(None)?;
    let built = kernels_in(&builder, arches, outs);
    builder.stop(built)
}

/// The builder's machine, started: what's run in it, and what's taken out of it.
pub(crate) struct Builder {
    runner: Runner,
    /// Debian's disk and the builder's, which its machine's disk is on.
    debian: String,
    image: String,
    machine: String,
}

impl Builder {
    /// The builder's disk, built if it isn't, and its machine, made if it isn't, started, booting
    /// `kernel` if it's given, else the bootstrap kernel, libkrunfw's (see kernel.rs): what builds
    /// our own. The builder's run by this machine's dev distribution, whichever: it's quick to
    /// build; on a Mac, without its kernel, which the builder builds. (On Linux too, for
    /// kernelception.rs: there `dist` builds without it.)
    pub(crate) fn start(kernel: Option<&Path>) -> Result<Builder> {
        let own = root().join("target/dist");
        match cfg!(target_os = "macos") {
            true => mac_runner(Profile::Dev, &own)?,
            false => linux_dists(Profile::Dev, &[(host(), own.clone())])?,
        }
        let kernel = match kernel {
            Some(kernel) => kernel.to_path_buf(),
            None => bootstrap_kernel()?,
        };
        let runner = Runner {
            cli: own.join("bottle-runner"),
            home: target().join("builder"),
        };
        let home = &runner.home;
        let bottle_runner = |args: &[&str]| runner.run(args);

        step(&format!("the builder, {DEBIAN} with what builds for Linux"));
        // Those it's built with alone: another changing makes no other builder.
        let features = home.join("features");
        let _ = fs::remove_dir_all(&features);
        fs::create_dir_all(&features).map_err(|e| format!("{}: {e}", features.display()))?;
        for feature in FEATURES_IN {
            let from = root().join("bottle/features").join(feature);
            run(Command::new("cp").arg("-R").arg(from).arg(&features))?;
        }
        let tar = pack(&features).map_err(|e| format!("{}: {e}", features.display()))?;
        // Debian, pulled once, and the builder on it, named by what built it.
        let debian = format!("debian-{}", &hex(&Sha256::digest(DEBIAN))[..12]);
        if !runner.disks()?.iter().any(|d| d.name == debian) {
            let pull = ["oci", "pull", DEBIAN, &debian, "--size", GIB];
            run(bottle_runner(&pull).stdout(Stdio::null()))?;
        }
        let disks = runner.disks()?;
        let there = |name: &str| disks.iter().find(|d| d.name == name);
        // Debian's environment, which every step and command in the builder has.
        let pulled =
            there(&debian).and_then(|d| d.labels.get(bottle_formats::image::OCI_ENV_LABEL));
        let mut env: BTreeMap<String, String> = match pulled {
            Some(env) => {
                serde_json::from_str(env).map_err(|e| format!("{debian}'s oci.env: {e}"))?
            }
            None => BTreeMap::new(),
        };
        let build = Build {
            steps: with_env(steps()?, &env),
            context: Some(Context {
                target: FEATURES.into(),
                bytes: tar.len() as u64,
            }),
            network: Network::Direct,
        };
        let mut hash = Sha256::new();
        hash.update(&debian);
        hash.update(serde_json::to_string(&build.steps).map_err(|e| e.to_string())?);
        hash.update(&tar);
        let image = format!("builder-image-{}", &hex(&hash.finalize())[..12]);
        if there(&image).is_none() {
            runner.build(&image, &debian, &build, &tar)?;
        }

        // A machine per builder, memory and CPUs: one of others is new, and the old one goes (and
        // any from when there was a builder per architecture).
        let mem = env::var("BOTTLE_BUILDER_MEM").unwrap_or_else(|_| MEM_MIB.into());
        let cpus = env::var("BOTTLE_BUILDER_CPUS").unwrap_or_else(|_| {
            std::thread::available_parallelism()
                .map_or(4, |n| n.get())
                .to_string()
        });
        // (-cargo: one with cargo's home mounted, not one from before it was.)
        let machine = format!("builder-{}-{mem}m-{cpus}c-cargo", &image[14..]);
        let listed: Vec<bottle_formats::listing::Machine> =
            serde_json::from_slice(&output(bottle_runner(&["vm", "ls", "--json"]))?)
                .map_err(|e| format!("bottle-runner vm ls: {e}"))?;
        let machines: Vec<&str> = listed.iter().map(|m| m.name.as_str()).collect();
        for old in machines
            .iter()
            .filter(|name| name.starts_with("builder-") && **name != machine)
        {
            run(&mut bottle_runner(&["vm", "delete", old, "-f"]))?;
        }
        if !machines.contains(&machine.as_str()) {
            let source = format!("{}:{SOURCE}:ro", root().display());
            let cargo = home.join("cargo");
            fs::create_dir_all(&cargo).map_err(|e| format!("{}: {e}", cargo.display()))?;
            let cargo = format!("{}:{CARGO}:rw", cargo.display());
            if there(&machine).is_none() {
                let root = [
                    "disk", "create", &machine, "--size", GIB, "--parent", &image,
                ];
                run(&mut bottle_runner(&root))?;
            }
            let at = format!("{machine}:/");
            let mut args = vec!["vm", "create", &machine, "--disk", &at];
            args.extend(["--cpus", &cpus, "--mem", &mem]);
            args.extend(["-v", &source, "-v", &cargo]);
            env.extend(ENV.map(|(k, v)| (k.to_string(), v.to_string())));
            let env: Vec<String> = env.iter().map(|(k, v)| format!("{k}={v}")).collect();
            for kv in &env {
                args.extend(["-e", kv]);
            }
            run(&mut bottle_runner(&args))?;
        }
        run(
            bottle_runner(&["vm", "start", &machine, "--net-direct"]).env("BOTTLE_KERNEL", &kernel)
        )?;
        Ok(Builder {
            runner,
            debian,
            image,
            machine,
        })
    }

    /// `argv`, run in the builder, in the repo, with cargo's builds and home where the builder
    /// keeps them.
    pub(crate) fn exec(&self, argv: &[&str]) -> Command {
        self.exec_in(&work(), argv)
    }

    /// `argv`, run in the builder, in the repo, with cargo's builds in `target_dir` there.
    pub(crate) fn exec_in(&self, target_dir: &Path, argv: &[&str]) -> Command {
        let target_dir = format!("CARGO_TARGET_DIR={}", target_dir.display());
        let cargo_home = format!("CARGO_HOME={CARGO}");
        let mut args = vec![
            "vm",
            "exec",
            &self.machine,
            "-w",
            SOURCE,
            "-e",
            &target_dir,
            "-e",
            &cargo_home,
            "--",
        ];
        args.extend_from_slice(argv);
        self.runner.run(&args)
    }

    /// `cargo xtask` with `args`, in the builder: its progress on stderr, nothing on stdout.
    fn xtask(&self, args: &str) -> Result<()> {
        self.xtask_in(&work(), args)
    }

    /// `cargo xtask` with `args`, in the builder, with cargo's builds in `target_dir` there.
    pub(crate) fn xtask_in(&self, target_dir: &Path, args: &str) -> Result<()> {
        run(self
            .exec_in(
                target_dir,
                &["sh", "-c", &format!("cargo xtask {args} 1>&2")],
            )
            .stdin(Stdio::null())
            .stdout(Stdio::null()))
    }

    /// The machine stopped, whether or not `built`; then, if it was, the disks it isn't on removed:
    /// old machines' own, then what they were on.
    pub(crate) fn stop(self, built: Result<()>) -> Result<()> {
        let stopped = run(&mut self.runner.run(&["vm", "stop", &self.machine]));
        built.and(stopped)?;
        let kept = [self.debian.as_str(), &self.image, &self.machine];
        let mut stale: Vec<Disk> = (self.runner.disks()?.into_iter())
            .filter(|d| !kept.contains(&d.name.as_str()))
            .filter(|d| {
                ["builder-", "debian-"]
                    .iter()
                    .any(|p| d.name.starts_with(p))
            })
            .collect();
        stale.sort_by_key(|d| (d.parent.is_none(), d.name.starts_with("builder-image-")));
        if stale.is_empty() {
            return Ok(());
        }
        let mut args = vec!["disk", "rm"];
        args.extend(stale.iter().map(|d| d.name.as_str()));
        output(self.runner.run(&args)).map(drop)
    }
}

/// One `cargo xtask dist` in the builder, for every target of `dists`; each distribution, out of
/// it, into its directory.
fn build_in(profile: Profile, builder: &Builder, dists: &[(String, PathBuf)]) -> Result<()> {
    let triples: Vec<&str> = dists.iter().map(|(t, _)| t.as_str()).collect();
    step(&format!("{}' dists, in the builder", triples.join(", ")));
    let targets: String = triples.iter().map(|t| format!(" --target {t}")).collect();
    builder.xtask(&format!("dist{}{targets}", profile.flag()))?;
    // Where that put each: as this Mac's xtask would, the VM's architecture being this Mac's.
    let vm = format!("{}-unknown-linux-musl", env::consts::ARCH);
    for (triple, out) in dists {
        let there = out_of(triple, &vm, &profile.dists(&work()));
        take_out(builder, &there, out)?;
    }
    Ok(())
}

/// One `cargo xtask kernel` in the builder, for every one of `arches`; each kernel's directory, out
/// of it, into its own here.
fn kernels_in(builder: &Builder, arches: &[String], outs: &[PathBuf]) -> Result<()> {
    step(&format!("{}' kernels, in the builder", arches.join(", ")));
    let args: String = arches.iter().map(|a| format!(" --arch {a}")).collect();
    builder.xtask(&format!("kernel{args}"))?;
    for (arch, out) in arches.iter().zip(outs) {
        take_out(builder, &own_kernel_out(&work(), arch), out)?;
    }
    Ok(())
}

/// Where the builder's cargo builds, by default, on its own disk.
pub(crate) fn work() -> PathBuf {
    Path::new(WORK).join("target")
}

/// The directory at `there`, in the builder, into `out`, replacing what was there.
pub(crate) fn take_out(builder: &Builder, there: &Path, out: &Path) -> Result<()> {
    // Replaced whole: what an older one had is gone.
    let _ = fs::remove_dir_all(out);
    fs::create_dir_all(out).map_err(|e| format!("{}: {e}", out.display()))?;
    let mut tar = builder
        .exec(&["tar", "-C", there.to_str().unwrap(), "-c", "."])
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

/// The builder's recipe, on Debian, for building for both of Linux's targets
/// (the repo's feature's rust targets): the `cc` and `rust` features as bottle installs features, their packages and the repo's
/// own feature's (what a bottle made for this repo builds Linux's distributions with) in one apt
/// step, then cc's and rust's install scripts (each run in its directory),
/// rust's with the targets the repo's feature asks it for.
///
/// The repo's feature is read from the working tree, as the build is: a bottle reads it from the
/// commit it starts at instead (bottle/engine/src/features/repo.rs).
fn steps() -> Result<Vec<Step>> {
    // bottle's features, borrowed: the same cc and rust a bottle gets.
    let features = root().join("bottle/features");
    let user: BTreeMap<String, String> = [
        ("_REMOTE_USER", "root"),
        ("_REMOTE_USER_HOME", "/root"),
        ("HOME", "/root"),
        ("DEBIAN_FRONTEND", "noninteractive"),
    ]
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .into();
    let repo = read_json(&root().join(".bottle/feature/devcontainer-feature.json"))?;
    let musl = repo["dependsOn"]["rust"]["targets"]
        .as_str()
        .ok_or(".bottle/feature: dependsOn names no rust targets for the builder to build")?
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
    for feature in FEATURES_IN {
        let spec = read_json(&features.join(feature).join("devcontainer-feature.json"))?;
        packages.extend(strings(
            &spec["customizations"]["bottle"]["apt"]["packages"],
        ));
    }
    let apt = &repo["customizations"]["bottle"]["apt"];
    packages.extend(strings(&apt["packages"]));
    let toolchain = toolchain(&strings(&apt["architectures"]), &packages);
    let mut steps = vec![Step::Run {
        run: vec!["/bin/sh".into(), "-c".into(), toolchain],
        env: user.clone(),
        cwd: None,
    }];
    for (feature, options) in [("cc", BTreeMap::new()), ("rust", rust)] {
        // A feature needn't have one, as bottle has it.
        if !features.join(feature).join("install.sh").exists() {
            continue;
        }
        let env = user.clone().into_iter().chain(options).collect();
        steps.push(Step::Run {
            run: vec!["/bin/sh".into(), "./install.sh".into()],
            env,
            cwd: Some(format!("{FEATURES}/{feature}")),
        });
    }
    Ok(steps)
}

/// `steps`, each with `env` under its own.
fn with_env(steps: Vec<Step>, env: &BTreeMap<String, String>) -> Vec<Step> {
    let under = |own: BTreeMap<String, String>| {
        let mut all = env.clone();
        all.extend(own);
        all
    };
    (steps.into_iter())
        .map(|step| match step {
            Step::Run { run, env, cwd } => Step::Run {
                run,
                env: under(env),
                cwd,
            },
            Step::Label { label, run, env } => Step::Label {
                label,
                run,
                env: under(env),
            },
        })
        .collect()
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

/// What `command` prints, its progress on stderr; it must succeed.
pub(crate) fn output(mut command: Command) -> Result<Vec<u8>> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_builder_installs_the_features_packages_and_the_toolchain_then_runs_their_scripts() {
        let steps = steps().unwrap();
        let run = |i: usize| match &steps[i] {
            Step::Run { run, env, cwd } => (run.clone(), env.clone(), cwd.clone()),
            step => panic!("step {i} is {step:?}"),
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
        assert_eq!(steps.len(), 3);
    }
}
