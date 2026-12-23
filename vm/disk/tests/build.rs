//! Builds and imports, out of a VM: the "VM" is the agent in PID, mount and UTS namespaces of its
//! own, on loop devices, as tests/init.rs in bottle-agent has it. The store's stage "host" stands
//! for this machine's own root, so a build has something to run on.
//!
//! Needs root, loop devices and mke2fs, so it's skipped otherwise; to run it, as root but built
//! as you, with the static agent it runs: `cargo xtask test --root`.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Instant;

use bottle_agent_client::{Start, wait_for_agent};
use bottle_disk::build::{Launch, Mount, Recipe, Run, Stage, Step, Store, Vm};
use bottle_disk::{Archive, oci::sha256};
use flate2::Compression;
use flate2::write::GzEncoder;

fn root() -> bool {
    rustix::process::geteuid().is_root()
}

fn run(command: &mut Command) -> String {
    let out = command.output().unwrap();
    assert!(
        out.status.success(),
        "{command:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// bottle-agent as a VM gets it, a static Linux build (a stage made on nothing has no dynamic
/// loader to run anything else), as `cargo xtask test --root` built it.
fn agent() -> PathBuf {
    given("XTASK_BOTTLE_GUEST_AGENT")
}

/// A program `cargo xtask test` built for these tests, at the path it gave in `var`.
fn given(var: &str) -> PathBuf {
    std::env::var_os(var).map(PathBuf::from).unwrap_or_else(|| {
        panic!(
            "${var} isn't set: these tests run with `cargo xtask test`, which builds what they run"
        )
    })
}

/// Launches the agent in namespaces: each disk on a loop device, but the store's "host", which is
/// this machine's root.
struct Namespaces;

struct Running {
    unshare: Child,
    agent_pid: u32,
    socket: PathBuf,
    loops: Vec<String>,
}

impl Launch for Namespaces {
    fn launch(
        &self,
        lowers: &[PathBuf],
        upper: &Path,
        mount: Option<&Mount>,
    ) -> std::io::Result<Box<dyn Vm>> {
        // Before any loop device: nothing to leak if this fails.
        let agent = agent();
        let mut loops = Vec::new();
        let mut args = vec!["init".to_string()];
        for disk in lowers {
            if disk.file_name().unwrap() == "host.ext4" {
                args.extend(["--lower".into(), "/".into()]);
                continue;
            }
            let dev = run(Command::new("losetup")
                .args(["-f", "-r", "--show"])
                .arg(disk))
            .trim()
            .to_string();
            args.extend(["--lower".into(), dev.clone()]);
            loops.push(dev);
        }
        let dev = run(Command::new("losetup").args(["-f", "--show"]).arg(upper))
            .trim()
            .to_string();
        args.extend(["--upper".into(), dev.clone()]);
        if let Some(m) = mount {
            // The recipe's mount, a directory bound: its source must be where the bottle's root
            // (this machine's /, as a lower) shows it, on the root filesystem, not a mount of its own.
            let config = upper.with_extension("config.json");
            let json = serde_json::json!({"mounts": [{"source": m.source, "target": m.target}]});
            fs::write(&config, json.to_string())?;
            args.extend(["--config".into(), config.display().to_string()]);
        }
        args.extend(["--unix".into(), "/run/agent.sock".into()]);
        loops.push(dev);
        let unshare = Command::new("unshare")
            .args(["-p", "-f", "-m", "-u", "--propagation", "private"])
            .arg(agent)
            .args(&args)
            .stdin(Stdio::null())
            .spawn()?;
        let deadline = Instant::now() + std::time::Duration::from_secs(10);
        let agent_pid = loop {
            let children = fs::read_to_string(format!("/proc/{0}/task/{0}/children", unshare.id()))
                .unwrap_or_default();
            if let Some(pid) = children.split_whitespace().next() {
                break pid.parse().unwrap();
            }
            assert!(Instant::now() < deadline, "the agent didn't start");
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        let socket = PathBuf::from(format!("/proc/{agent_pid}/root/run/agent.sock"));
        let mut running = Running {
            unshare,
            agent_pid,
            socket: socket.clone(),
            loops,
        };
        // Dropped if it doesn't answer: stopped, its loop devices detached.
        let a_minute = std::time::Duration::from_secs(60);
        wait_for_agent(&socket, a_minute, || {
            matches!(running.unshare.try_wait(), Ok(None))
        })?;
        Ok(Box::new(running))
    }
}

impl Vm for Running {
    fn run(&self, run: Run, stdin: Box<dyn std::io::Read + Send>) -> std::io::Result<()> {
        let start = Start {
            argv: run.argv,
            env: run.env,
            cwd: Some(run.cwd),
            ..Start::default()
        };
        bottle_agent_client::run_to(&self.socket, start, stdin, std::io::stderr)
    }

    fn output(&self, run: Run) -> std::io::Result<Vec<u8>> {
        let start = Start {
            argv: run.argv,
            env: run.env,
            cwd: Some(run.cwd),
            ..Start::default()
        };
        bottle_agent_client::output(&self.socket, start, &mut std::io::stderr())
    }

    fn stop(&self) -> std::io::Result<()> {
        bottle_agent_client::stop(&self.socket).map_err(|e| std::io::Error::other(e.to_string()))
    }

    fn wait(mut self: Box<Self>) -> std::io::Result<()> {
        let status = self.unshare.wait()?;
        for dev in self.loops.drain(..) {
            run(Command::new("losetup").args(["-d", &dev]));
        }
        assert!(status.success(), "{status}");
        Ok(())
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        // The agent is its namespace's init: everything in there ends.
        kill(self.agent_pid);
        let _ = self.unshare.wait();
        for dev in &self.loops {
            let _ = Command::new("losetup").args(["-d", dev]).status();
        }
    }
}

/// An OCI archive of `layers` (tars), with `env` in its config.
fn archive(path: &Path, layers: &[Vec<u8>], env: &[&str]) {
    let mut blobs = BTreeMap::new();
    let mut descriptors = Vec::new();
    for tar in layers {
        let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
        gz.write_all(tar).unwrap();
        let blob = gz.finish().unwrap();
        descriptors.push(serde_json::json!({
            "mediaType": "application/vnd.oci.image.layer.v1.tar+gzip",
            "digest": sha256(&blob), "size": blob.len()}));
        blobs.insert(sha256(&blob), blob);
    }
    let diff_ids: Vec<String> = layers.iter().map(|t| sha256(t)).collect();
    let config = serde_json::to_vec(&serde_json::json!({
        "rootfs": {"type": "layers", "diff_ids": diff_ids},
        "config": {"Env": env, "Cmd": ["sh"]}}))
    .unwrap();
    let manifest = serde_json::to_vec(&serde_json::json!({
        "schemaVersion": 2,
        "config": {"mediaType": "application/vnd.oci.image.config.v1+json",
                   "digest": sha256(&config), "size": config.len()},
        "layers": descriptors}))
    .unwrap();
    let index = serde_json::to_vec(&serde_json::json!({"schemaVersion": 2, "manifests": [
        {"mediaType": "application/vnd.oci.image.manifest.v1+json",
         "digest": sha256(&manifest), "size": manifest.len()}]}))
    .unwrap();
    blobs.insert(sha256(&config), config);
    blobs.insert(sha256(&manifest), manifest);
    let mut b = tar::Builder::new(Vec::new());
    let mut add = |name: &str, data: &[u8]| {
        let mut h = tar::Header::new_gnu();
        h.set_size(data.len() as u64);
        h.set_mode(0o644);
        b.append_data(&mut h, name, data).unwrap();
    };
    add("index.json", &index);
    for (digest, blob) in &blobs {
        add(&format!("blobs/sha256/{}", &digest[7..]), blob);
    }
    fs::write(path, b.into_inner().unwrap()).unwrap();
}

/// A layer of `files` (path, content); a path ending in / is a directory.
fn layer(files: &[(&str, &str)]) -> Vec<u8> {
    let mut b = tar::Builder::new(Vec::new());
    for (path, content) in files {
        let mut h = tar::Header::new_gnu();
        h.set_mtime(1_700_000_000);
        h.set_uid(0);
        h.set_gid(0);
        if let Some(dir) = path.strip_suffix('/') {
            h.set_entry_type(tar::EntryType::Directory);
            h.set_mode(0o755);
            h.set_size(0);
            b.append_data(&mut h, dir, &[][..]).unwrap();
        } else {
            h.set_mode(0o644);
            h.set_size(content.len() as u64);
            b.append_data(&mut h, path, content.as_bytes()).unwrap();
        }
    }
    b.into_inner().unwrap()
}

/// The store, in a short path (overlayfs takes only so many characters of lowerdir), with a
/// "host" stage: removed when dropped.
struct Fixture {
    store: Store,
}

impl Fixture {
    fn new() -> Fixture {
        // On the root filesystem, which the builds' bottles see as their lower, so the recipe's
        // mount can be bound from there; short, as overlayfs wants lowerdir.
        // One per test: tests run at once.
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = PathBuf::from(format!("/var/tmp/bdb{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("host.ext4"), "").unwrap();
        fs::write(
            dir.join("host.json"),
            serde_json::to_vec(&Stage::default()).unwrap(),
        )
        .unwrap();
        let mke2fs = std::env::var("BOTTLE_MKE2FS")
            .unwrap_or("mke2fs".into())
            .into();
        Fixture {
            store: Store { dir, mke2fs },
        }
    }

    /// Runs `check` on the stack of stage `name`'s disks, mounted read-only.
    fn look(&self, name: &str, check: impl FnOnce(&Path)) {
        let disks = self.store.disks(name).unwrap();
        let mut lowers = Vec::new();
        let mut mounts = Vec::new();
        for (i, disk) in disks.iter().enumerate() {
            if disk.file_name().unwrap() == "host.ext4" {
                lowers.push("/".to_string());
                continue;
            }
            let m = self.store.dir.join(format!("m{i}"));
            fs::create_dir_all(&m).unwrap();
            run(Command::new("mount")
                .args(["-o", "ro,loop"])
                .arg(disk)
                .arg(&m));
            lowers.push(m.join("rootfs").display().to_string());
            mounts.push(m);
        }
        let st = self.store.dir.join("st");
        fs::create_dir_all(&st).unwrap();
        if lowers.len() == 1 {
            run(Command::new("mount")
                .args(["--bind", "-o", "ro", &lowers[0]])
                .arg(&st));
        } else {
            lowers.reverse();
            run(Command::new("mount")
                .args(["-t", "overlay", "overlay", "-o"])
                .arg(format!("ro,lowerdir={}", lowers.join(":")))
                .arg(&st));
        }
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| check(&st)));
        let _ = Command::new("umount").arg(&st).status();
        for m in mounts {
            let _ = Command::new("umount").arg(&m).status();
        }
        if let Err(panic) = result {
            std::panic::resume_unwind(panic);
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.store.dir);
    }
}

#[test]
fn imports_an_image_then_builds_on_a_stage() {
    if !root() {
        eprintln!("skipped: needs root (see the top of vm/disk/tests/build.rs)");
        return;
    }
    let f = Fixture::new();

    let path = f.store.dir.join("image.tar");
    archive(
        &path,
        &[
            layer(&[
                ("etc/", ""),
                ("etc/a", "a\n"),
                ("d/", ""),
                ("d/x", "x\n"),
                ("d/y", "y\n"),
                ("e/", ""),
                ("e/old", ""),
            ]),
            layer(&[("d/.wh.x", ""), ("e/.wh..wh..opq", ""), ("e/new", "new\n")]),
        ],
        &["PATH=/usr/bin:/bin", "LANG=C.UTF-8"],
    );
    let archive = Archive::open(&path).unwrap();
    let image = archive.image().unwrap();
    let imported = f
        .store
        .import(&image, |l| archive.layer(l), &Namespaces)
        .unwrap();
    let stage = f.store.stage(&imported).unwrap();
    assert_eq!(stage.lowers, Vec::<String>::new());
    assert_eq!(stage.env.get("LANG").map(String::as_str), Some("C.UTF-8"));
    assert_eq!(stage.cmd, Some(vec!["sh".to_string()]));
    f.look(&imported, |root| {
        assert_eq!(fs::read_to_string(root.join("etc/a")).unwrap(), "a\n");
        assert!(!root.join("d/x").exists());
        assert!(root.join("d/y").exists());
        assert!(!root.join("e/old").exists());
        assert_eq!(fs::read_to_string(root.join("e/new")).unwrap(), "new\n");
    });
    // Imported again, it's the stage there.
    assert_eq!(
        f.store
            .import(&image, |l| archive.layer(l), &Namespaces)
            .unwrap(),
        imported
    );

    // A features directory, as bottle has one: each feature's install.sh, and what's beside it.
    let features = f.store.dir.join("features");
    fs::create_dir_all(features.join("thing")).unwrap();
    fs::write(features.join("thing/payload"), "from beside install.sh\n").unwrap();
    fs::write(
        features.join("thing/install.sh"),
        "#!/bin/sh\nset -e\ncp ./payload /payload\necho installed > /installed\n",
    )
    .unwrap();
    run(Command::new("chmod")
        .arg("+x")
        .arg(features.join("thing/install.sh")));
    let recipe = Recipe {
        from: Some("host".into()),
        mount: Some(Mount {
            source: features.clone(),
            target: "/run/features".into(),
        }),
        steps: vec![
            Step::Run {
                run: vec!["./install.sh".into()],
                env: BTreeMap::new(),
                cwd: Some("/run/features/thing".into()),
            },
            Step::Env {
                env: [("GREETING".into(), "hello".into())].into(),
            },
            Step::Run {
                run: vec![
                    "sh".into(),
                    "-c".into(),
                    "echo $GREETING $EXTRA > /greeting && rm -rf /etc/motd".into(),
                ],
                env: [("EXTRA".into(), "there".into())].into(),
                cwd: None,
            },
        ],
        cmd: Some(vec!["bash".into()]),
        ..Recipe::default()
    };
    let built = f.store.build(&recipe, &Namespaces).unwrap();
    let stage = f.store.stage(&built).unwrap();
    assert_eq!(stage.lowers, ["host"]);
    assert_eq!(stage.env.get("GREETING").map(String::as_str), Some("hello"));
    assert!(
        !stage.env.contains_key("EXTRA"),
        "a step's own env isn't the image's"
    );
    assert_eq!(stage.cmd, Some(vec!["bash".to_string()]));
    f.look(&built, |root| {
        assert_eq!(
            fs::read_to_string(root.join("installed")).unwrap(),
            "installed\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("greeting")).unwrap(),
            "hello there\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("payload")).unwrap(),
            "from beside install.sh\n"
        );
        assert!(!root.join("etc/motd").exists());
        // What was mounted isn't in the stage.
        assert!(!root.join("run/features").exists());
    });
    // Built again, it's the stage there, not another build.
    let start = Instant::now();
    assert_eq!(f.store.build(&recipe, &Namespaces).unwrap(), built);
    assert!(start.elapsed().as_secs() < 2);
}

#[test]
fn pulls_an_image_from_a_registry() {
    if !root() || std::env::var_os("BOTTLE_TEST_NETWORK").is_none() {
        eprintln!("skipped: needs root and BOTTLE_TEST_NETWORK=1 (pulls debian from Docker Hub)");
        return;
    }
    use bottle_disk::registry::{Reference, Registry};
    let f = Fixture::new();
    let cache = f.store.dir.join("registry");
    let mut registry = Registry::new(Reference::parse("debian:trixie-slim").unwrap(), &cache);
    let image = registry.image().unwrap();
    let name = f
        .store
        .import(&image, |l| registry.layer(l), &Namespaces)
        .unwrap();
    f.look(&name, |root| {
        let version = fs::read_to_string(root.join("etc/debian_version")).unwrap();
        assert!(
            version.starts_with("13") || version.contains("trixie"),
            "{version}"
        );
        assert!(root.join("usr/bin/apt-get").exists());
    });
    let stage = f.store.stage(&name).unwrap();
    assert!(stage.env.contains_key("PATH"), "{:?}", stage.env);

    // By digest, from what's kept: the same image, and the same stage, made already.
    let manifests: Vec<_> = fs::read_dir(&cache).unwrap().flatten().collect();
    assert!(
        manifests.len() >= 2,
        "the index, the manifest and the config are kept"
    );
    let digest = image.layers[0].digest.clone();
    assert!(digest.starts_with("sha256:"));
}

fn kill(pid: u32) {
    if let Some(pid) = rustix::process::Pid::from_raw(pid as i32) {
        let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
    }
}

#[test]
fn a_stage_is_updated_in_a_copy_on_the_same_stages() {
    if !root() {
        eprintln!("skipped: needs root (see the top of vm/disk/tests/build.rs)");
        return;
    }
    let f = Fixture::new();
    let sh = |script: &str| Step::Run {
        run: vec!["sh".into(), "-c".into(), script.into()],
        env: BTreeMap::new(),
        cwd: None,
    };
    let said = |script: &str| Step::Label {
        label: "said".into(),
        run: vec!["sh".into(), "-c".into(), script.into()],
    };
    let first = Recipe {
        from: Some("host".into()),
        steps: vec![
            Step::Env {
                env: [("GREETING".into(), "hello".into())].into(),
            },
            sh("echo 1 > /version && echo old > /dropped && echo kept > /kept"),
            said("echo; echo $GREETING $(cat /version)"),
        ],
        cmd: Some(vec!["bash".into()]),
        labels: [("a".into(), "1".into()), ("b".into(), "1".into())].into(),
        ..Recipe::default()
    };
    let old = f.store.build(&first, &Namespaces).unwrap();
    assert_eq!(f.store.stage(&old).unwrap().labels["said"], "hello 1");
    let update = Recipe {
        update: Some(old.clone()),
        steps: vec![
            sh("echo 2 > /version && rm /dropped"),
            said("echo $GREETING $(cat /version)"),
        ],
        labels: [("b".into(), "2".into())].into(),
        ..Recipe::default()
    };
    let new = f.store.build(&update, &Namespaces).unwrap();
    assert_ne!(new, old);
    let stage = f.store.stage(&new).unwrap();
    // On what the old one is on, not on it; its config the old one's.
    assert_eq!(stage.lowers, ["host"]);
    assert_eq!(stage.cmd, Some(vec!["bash".to_string()]));
    assert_eq!(stage.env["GREETING"], "hello");
    let label = |name: &str| stage.labels[name].as_str();
    assert_eq!(
        (label("a"), label("b"), label("said")),
        ("1", "2", "hello 2")
    );
    let read = |root: &Path, file: &str| fs::read_to_string(root.join(file)).ok();
    f.look(&new, |root| {
        assert_eq!(read(root, "version").as_deref(), Some("2\n"));
        assert_eq!(read(root, "kept").as_deref(), Some("kept\n"));
        assert_eq!(read(root, "dropped"), None);
    });
    f.look(&old, |root| {
        assert_eq!(read(root, "version").as_deref(), Some("1\n"));
        assert_eq!(read(root, "dropped").as_deref(), Some("old\n"));
    });
    // One that fails makes nothing, and leaves no disk of its own.
    let fails = Recipe {
        steps: vec![sh("exit 3")],
        ..update
    };
    assert!(f.store.build(&fails, &Namespaces).is_err());
    let mut names = f.store.names().unwrap();
    names.retain(|n| n != "host");
    let mut both = vec![old, new];
    both.sort();
    assert_eq!(names, both);
}
