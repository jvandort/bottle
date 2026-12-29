//! bottle-runner's machine commands (`vm ...`) end to end, out of a VM: $BOTTLE_BOOT is a stand-in for `boot`
//! (stand_in_boot.py) that runs the agent in PID, mount and UTS namespaces of its own on loop
//! devices, its socket linked to where boot's would be. Each machine's root is on a disk, "host",
//! which the stand-in takes to be this machine's own root.
//!
//! Needs root, loop devices, mke2fs and python3, so it's skipped otherwise; to run it, as root but
//! built as you: `cargo xtask test --root`.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

/// bottle-runner, run as bottle-vm's command line `args` would be: its own (disk, boot), or a
/// machine's, under `vm`.
fn bottle_vm(args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_bottle-runner"));
    if !matches!(args.first(), Some(&"disk" | &"boot")) {
        command.arg("vm");
    }
    command.args(args);
    command
}

/// boot's arguments taken, the agent run in namespaces in a VM's place.
const STAND_IN: &str = include_str!("stand_in_boot.py");

fn root() -> bool {
    rustix::process::geteuid().is_root()
}

/// bottle-agent, as `cargo xtask test` built it: another package's binary, which cargo doesn't hand
/// this test.
fn agent() -> PathBuf {
    given("XTASK_BOTTLE_AGENT")
}

/// A program `cargo xtask test` built for these tests, at the path it gave in `var`.
fn given(var: &str) -> PathBuf {
    std::env::var_os(var).map(PathBuf::from).unwrap_or_else(|| {
        panic!(
            "${var} isn't set: these tests run with `cargo xtask test`, which builds what they run"
        )
    })
}

struct Fixture {
    dir: PathBuf,
    agent: PathBuf,
}

impl Fixture {
    fn new() -> Fixture {
        // Short: overlayfs takes only so many characters of lowerdir.
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = PathBuf::from(format!("/tmp/bcm{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("home/disks")).unwrap();
        fs::create_dir_all(dir.join("share")).unwrap();
        fs::write(dir.join("share/f"), "shared\n").unwrap();
        let stand_in = dir.join("boot");
        fs::write(&stand_in, STAND_IN).unwrap();
        Command::new("chmod")
            .arg("+x")
            .arg(&stand_in)
            .status()
            .unwrap();
        let f = Fixture {
            dir,
            agent: agent(),
        };
        f.ok(&["disk", "create", "host", "--size", "1"]);
        f
    }

    /// Makes disk `name`, on "host", for a machine's root.
    fn root(&self, name: &str) {
        self.ok(&["disk", "create", name, "--size", "1", "--parent", "host"]);
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = bottle_vm(args);
        command
            .env("BOTTLE_VM_HOME", self.dir.join("home"))
            .env("BOTTLE_BOOT", self.dir.join("boot"))
            .env("BOTTLE_TEST_AGENT", &self.agent)
            .env(
                "BOTTLE_MKE2FS",
                std::env::var("XTASK_MKE2FS")
                    .or_else(|_| std::env::var("BOTTLE_MKE2FS"))
                    .unwrap_or("mke2fs".into()),
            );
        command
    }

    fn cli(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    /// Runs `args`, which must succeed: its stdout.
    fn ok(&self, args: &[&str]) -> String {
        let out = self.cli(args);
        assert!(
            out.status.success(),
            "{args:?}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // A machine left running by a failure: killed, its namespace and loop devices with it.
        let _ = self.cli(&["delete", "m1", "-f"]);
        let _ = self.cli(&["delete", "m2", "-f"]);
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn machines_are_made_started_used_stopped_and_deleted() {
    if !root() {
        eprintln!("skipped: needs root (see the top of bottle/runner/tests/machine.rs)");
        return;
    }
    let f = Fixture::new();
    let share = format!("{}:/mnt/share:ro", f.dir.join("share").display());
    f.root("m1");
    f.ok(&[
        "create",
        "m1",
        "--disk",
        "m1:/",
        "-e",
        "GREETING=hello there",
        "-v",
        &share,
        "--workdir",
        "/mnt/share",
        "--label",
        "thread=fix-it",
        "--nested",
        "--",
        "sh",
        "-c",
        "echo $GREETING > /run/ran; exec sleep 1000",
    ]);
    assert_eq!(f.ok(&["status", "m1"]), "created\n");
    let listed: serde_json::Value = serde_json::from_str(&f.ok(&["ls", "--json"])).unwrap();
    assert_eq!(
        (
            &listed[0]["name"],
            &listed[0]["state"],
            &listed[0]["labels"]
        ),
        (
            &serde_json::json!("m1"),
            &serde_json::json!("created"),
            &serde_json::json!({"thread": "fix-it"})
        )
    );
    assert_eq!(listed[0]["disks"], serde_json::json!({"/": "m1"}));
    assert!(f.ok(&["ls"]).contains("thread=fix-it"));
    assert!(!f.cli(&["create", "m1", "--disk", "m1:/"]).status.success());

    f.ok(&["start", "m1"]);
    assert_eq!(
        f.ok(&["status", "m1", "--json"]),
        "{\"name\":\"m1\",\"state\":\"running\"}\n"
    );
    let options =
        fs::read_to_string(f.dir.join("home/krun/machines/m1/boot-options.json")).unwrap();
    assert!(options.contains("\"--nested\": true"), "{options}");
    let exec = |script: &str| f.ok(&["exec", "m1", "--", "sh", "-c", script]);
    assert_eq!(
        exec("cat /proc/sys/kernel/hostname; echo $GREETING; cat /mnt/share/f"),
        "m1\nhello there\nshared\n"
    );
    // What it runs at each start is running, with its environment.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !f
        .cli(&["exec", "m1", "--", "test", "-e", "/run/ran"])
        .status
        .success()
    {
        assert!(
            std::time::Instant::now() < deadline,
            "its command didn't run"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(exec("cat /run/ran"), "hello there\n");
    // By name, at the top level, in its creator's directory unless the command says.
    assert_eq!(f.ok(&["exec", "m1", "--", "pwd"]), "/mnt/share\n");
    assert_eq!(f.ok(&["exec", "m1", "-w", "/", "--", "pwd"]), "/\n");
    assert_eq!(f.ok(&["status", "m1"]), "running\n");
    exec("echo kept > /kept");

    f.ok(&["stop", "m1"]);
    assert_eq!(f.ok(&["status", "m1"]), "stopped\n");
    let out = f.cli(&["shell", "m1"]);
    assert!(!out.status.success()); // not started for it: bottle starts bottles
    assert!(String::from_utf8_lossy(&out.stderr).contains("m1 isn't running"));
    let out = f.cli(&["exec", "m1", "--", "true"]);
    assert!(String::from_utf8_lossy(&out.stderr).contains("m1 isn't running"));
    // One that isn't there at all says so, as status does.
    let out = f.cli(&["exec", "none", "--", "true"]);
    assert!(String::from_utf8_lossy(&out.stderr).contains("no machine none"));
    // A pid file its VM left (a crash, a reboot), naming a pid something else has now: it isn't
    // running, and nothing kills that something else.
    let mut other = Command::new("sleep").arg("60").spawn().unwrap();
    let pid_file = f.dir.join("home/krun/machines/m1/pid");
    fs::write(&pid_file, other.id().to_string()).unwrap();
    assert_eq!(f.ok(&["status", "m1"]), "stopped\n");
    f.ok(&["stop", "m1"]);
    assert!(
        other.try_wait().unwrap().is_none(),
        "stop killed what the pid file named"
    );
    fs::write(&pid_file, other.id().to_string()).unwrap();
    let disk = f.dir.join("home/disks/m1.ext4");
    let fsck = Command::new("e2fsck")
        .arg("-fn")
        .arg(&disk)
        .output()
        .unwrap();
    assert!(
        fsck.status.success(),
        "{}",
        String::from_utf8_lossy(&fsck.stdout)
    );
    assert!(!f.cli(&["exec", "m1", "--", "true"]).status.success());

    // Its disk is kept between runs.
    f.ok(&["start", "m1"]);
    assert_eq!(exec("cat /kept"), "kept\n");
    f.ok(&["stop", "m1"]);

    // Forced, it kills only its own VM: not what a pid file it left names.
    fs::write(&pid_file, other.id().to_string()).unwrap();
    f.ok(&["delete", "m1", "-f"]);
    assert!(
        other.try_wait().unwrap().is_none(),
        "delete -f killed what the pid file named"
    );
    let _ = other.kill();
    let _ = other.wait();
    assert!(!f.dir.join("home/krun/machines/m1").exists());
    // Its disks outlive it.
    assert!(f.dir.join("home/disks/m1.ext4").exists());
    assert!(!f.cli(&["status", "m1"]).status.success());
    assert_eq!(f.ok(&["ls", "--json"]), "[]\n");
}

#[test]
fn a_machine_made_with_a_network_policy_starts_with_it_and_its_caching_ca() {
    if !root() {
        eprintln!("skipped: needs root (see the top of bottle/runner/tests/machine.rs)");
        return;
    }
    let f = Fixture::new();
    let bad = f.dir.join("bad.json");
    fs::write(&bad, r#"{"routes": [{"host": "x.example"}]}"#).unwrap();
    f.root("m2");
    let refused = f.cli(&["create", "m2", "--disk", "m2:/", "--network"]);
    assert!(!refused.status.success());
    let refused = f.cli(&[
        "create",
        "m2",
        "--disk",
        "m2:/",
        "--network",
        &bad.display().to_string(),
    ]);
    assert!(!refused.status.success(), "a policy that isn't one");
    let policy = f.dir.join("network.json");
    fs::write(
        &policy,
        r#"{"cache": [{"host": "repo.example"}],
            "routes": [{"host": "api.example", "port": 443, "socket": "/nowhere.sock"}]}"#,
    )
    .unwrap();
    f.ok(&[
        "create",
        "m2",
        "--disk",
        "m2:/",
        "--network",
        &policy.display().to_string(),
    ]);
    // Its caching CA, for its policy's hosts, made as it starts: the one there is.
    let ca = || {
        let dir = f.dir.join("home/krun/ca/m2");
        let [entry] = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| !p.file_name().unwrap().to_string_lossy().starts_with('.'))
            .collect::<Vec<_>>()
            .try_into()
            .unwrap();
        fs::read_to_string(entry.join("ca.crt")).unwrap()
    };
    // Started with nothing but its name; the network's its own.
    let refused = f.cli(&["start", "m2", "--net-direct"]);
    assert!(!refused.status.success(), "another network than its own");
    f.ok(&["start", "m2"]);
    let machine = f.dir.join("home/krun/machines/m2");
    let options: serde_json::Value =
        serde_json::from_slice(&fs::read(machine.join("boot-options.json")).unwrap()).unwrap();
    assert_eq!(
        options["--network"],
        machine.join("network.json").display().to_string()
    );
    assert_eq!(options["--ca"], "m2");
    let pem = ca();
    assert!(pem.starts_with("-----BEGIN CERTIFICATE-----"));
    // Given again, stopped only: its CA follows its hosts.
    let other = f.dir.join("other.json");
    fs::write(&other, r#"{"cache": [{"host": "other.example"}]}"#).unwrap();
    let other = other.display().to_string();
    let refused = f.cli(&["configure", "m2", "--network", &other]);
    assert!(!refused.status.success(), "running");
    let config = || -> serde_json::Value {
        serde_json::from_slice(&fs::read(machine.join("config.json")).unwrap()).unwrap()
    };
    let made = config();
    let refused = f.cli(&["configure", "m2", "--mem", "3072"]);
    assert!(!refused.status.success(), "running");
    assert_eq!(config(), made);
    f.ok(&["stop", "m2"]);
    f.ok(&["configure", "m2", "--network", &other]);
    assert_eq!(config(), made);
    // Its memory, and whether it runs VMs, too: nothing else of it changes.
    f.ok(&["configure", "m2", "--mem", "3072", "--nested"]);
    let mut wanted = made.clone();
    wanted["mem_mib"] = 3072.into();
    wanted["nested"] = true.into();
    assert_eq!(config(), wanted);
    f.ok(&["configure", "m2", "--no-nested"]);
    wanted.as_object_mut().unwrap().remove("nested");
    assert_eq!(config(), wanted);
    for bad in [&["--mem", "lots"][..], &["--mem", "0"], &["--mem"], &[]] {
        let refused = f.cli(&[&["configure", "m2"], bad].concat());
        assert!(!refused.status.success(), "{bad:?}");
    }
    assert_eq!(config(), wanted);
    // Stopped, it isn't started by what's only for one that's running.
    let refused = f.cli(&["exec", "m2", "--if-running", "--", "true"]);
    assert!(!refused.status.success());
    assert_eq!(f.ok(&["status", "m2"]), "stopped\n");
    // Else it's started by what needs it running: nothing else is needed.
    f.ok(&["exec", "m2", "--", "true"]);
    assert_ne!(ca(), pem);
    f.ok(&["exec", "m2", "--if-running", "--", "true"]);
    assert_eq!(f.ok(&["status", "m2"]), "running\n");
    f.ok(&["stop", "m2"]);
    f.ok(&["start", "m2"]);
    assert_eq!(f.ok(&["status", "m2"]), "running\n");
    f.ok(&["delete", "m2", "-f"]);
}

#[test]
fn a_mounted_disk_outlives_its_machine_grows_gives_back_what_is_deleted_and_moves() {
    if !root() {
        eprintln!("skipped: needs root (see the top of bottle/runner/tests/machine.rs)");
        return;
    }
    let f = Fixture::new();
    let image = f.dir.join("home/disks/v1.ext4");
    let used = || {
        use std::os::unix::fs::MetadataExt;
        fs::metadata(&image).unwrap().blocks() * 512
    };
    let listed = || -> BTreeMap<String, serde_json::Value> {
        let all: Vec<serde_json::Value> =
            serde_json::from_str(&f.ok(&["disk", "ls", "--json"])).unwrap();
        all.into_iter()
            .map(|d| (d["name"].as_str().unwrap().to_string(), d))
            .collect()
    };
    f.ok(&["disk", "create", "v1", "--size", "1"]);
    assert!(
        !f.cli(&["disk", "create", "v1", "--size", "1"])
            .status
            .success()
    );
    let disks = listed();
    assert_eq!(disks["v1"]["size_gib"], 1);
    assert!(disks["v1"].get("machine").is_none() && disks["v1"].get("parent").is_none());
    assert!(
        used() < 64 << 20,
        "a new disk takes up next to nothing: {}",
        used()
    );

    f.root("m1");
    f.ok(&["create", "m1", "--disk", "m1:/", "--disk", "v1:/data"]);
    // What's refused of disks and machines is bottle-vm's disks.rs's, but for what the CLI is given.
    let refused = |args: &[&str], said: &str| {
        let out = f.cli(args);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success() && stderr.contains(said),
            "{args:?}: {stderr}"
        );
    };
    f.root("m2");
    refused(
        &["create", "m2", "--disk", "m2:/", "--disk", "nope:/data"],
        "no disk nope",
    );
    refused(&["create", "m2", "--disk", "m2"], "not DISK:TARGET");
    f.ok(&["disk", "rm", "m2"]);

    f.ok(&["start", "m1"]);
    let exec = |script: &str| f.ok(&["exec", "m1", "-u", "genie", "--", "sh", "-c", script]);
    // Its root is the bottle's user's: genie's, UID 1000.
    assert_eq!(exec("stat -c %u /data"), "1000\n");
    assert!(exec("grep ' /data ' /proc/mounts").contains("discard"));
    // The machine's root is mounted as every read-write disk is.
    let mounts = exec("cat /proc/mounts");
    assert!(
        mounts
            .lines()
            .filter(|l| l.contains(" ext4 ") && !l.contains(" ro,") && !l.contains(" /data "))
            .all(|l| l.contains("discard")),
        "{mounts}"
    );
    exec("echo kept > /data/kept; head -c 200000000 /dev/urandom > /data/big; sync");
    assert!(used() > 190 << 20, "{}", used());
    // Not while it's running: it's changing.
    assert!(!f.cli(&["disk", "send", "v1"]).status.success());
    // What's deleted is given back, as it goes.
    exec("rm /data/big; sync");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while used() > 100 << 20 {
        assert!(
            std::time::Instant::now() < deadline,
            "not given back: {}",
            used()
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    f.ok(&["stop", "m1"]);
    let fsck = Command::new("e2fsck")
        .arg("-fn")
        .arg(&image)
        .output()
        .unwrap();
    assert!(
        fsck.status.success(),
        "{}",
        String::from_utf8_lossy(&fsck.stdout)
    );

    // It only grows; its filesystem grows to fit as it's mounted.
    let refused = f.cli(&["disk", "grow", "v1", "--size", "0"]);
    assert!(String::from_utf8_lossy(&refused.stderr).contains("only grows"));
    f.ok(&["disk", "grow", "v1", "--size", "2"]);
    // A root grows the same way.
    f.ok(&["disk", "grow", "m1", "--size", "2"]);
    let refused = f.cli(&["disk", "grow", "host", "--size", "2"]);
    assert!(String::from_utf8_lossy(&refused.stderr).contains("never changes"));
    f.ok(&["start", "m1"]);
    let size: u64 = exec("df -k --output=size /data | tail -1")
        .trim()
        .parse()
        .unwrap();
    assert!(size > 1800 * 1024, "{size} KiB");
    let size: u64 = exec("df -k --output=size / | tail -1")
        .trim()
        .parse()
        .unwrap();
    assert!(size > 1800 * 1024, "the root: {size} KiB");
    assert_eq!(exec("cat /data/kept"), "kept\n");
    f.ok(&["delete", "m1"]);
    // Its disks outlive it, mounted by none.
    let disks = listed();
    assert!(disks["m1"].get("machine").is_none());
    assert!(disks["v1"].get("machine").is_none());
    f.ok(&["disk", "rm", "m1"]);

    // Its machine gone, it's still there, and moves as a stream.
    let stream = f.dir.join("stream");
    let sent = f
        .command(&["disk", "send", "v1"])
        .stdout(fs::File::create(&stream).unwrap())
        .status()
        .unwrap();
    assert!(sent.success());
    assert!(fs::metadata(&stream).unwrap().len() < 64 << 20);
    let received = f
        .command(&["disk", "receive", "v2"])
        .stdin(fs::File::open(&stream).unwrap())
        .status()
        .unwrap();
    assert!(received.success());
    f.root("m2");
    f.ok(&["create", "m2", "--disk", "m2:/", "--disk", "v2:/data"]);
    f.ok(&["start", "m2"]);
    assert_eq!(f.ok(&["exec", "m2", "--", "cat", "/data/kept"]), "kept\n");
    f.ok(&["delete", "m2"]);
    f.ok(&["disk", "rm", "v1", "v2", "m2"]);
    assert_eq!(listed().keys().collect::<Vec<_>>(), ["host"]);
}
