//! `bottle-vm machine` end to end, out of a VM: $BOTTLE_BOOT is a stand-in for `bottle-vm boot`
//! (stand_in_boot.py) that runs the agent in PID, mount and UTS namespaces of its own on loop
//! devices, its socket linked to where boot's would be. The machines are on a kept disk, "host",
//! which the stand-in takes to be this machine's own root.
//!
//! Needs root, loop devices, mke2fs and python3, so it's skipped otherwise; to run it, as root but
//! built as you: `cargo xtask test --root`.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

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
        fs::create_dir_all(dir.join("home/stages")).unwrap();
        fs::write(dir.join("home/stages/host.ext4"), "").unwrap();
        fs::write(
            dir.join("home/stages/host.json"),
            r#"{"labels":{"whose":"the test's"},"made":1}"#,
        )
        .unwrap();
        fs::create_dir_all(dir.join("share")).unwrap();
        fs::write(dir.join("share/f"), "shared\n").unwrap();
        let stand_in = dir.join("boot");
        fs::write(&stand_in, STAND_IN).unwrap();
        Command::new("chmod")
            .arg("+x")
            .arg(&stand_in)
            .status()
            .unwrap();
        Fixture {
            dir,
            agent: agent(),
        }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_bottle-vm"));
        command
            .args(args)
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
        eprintln!("skipped: needs root (see the top of vm/cli/tests/machine.rs)");
        return;
    }
    let f = Fixture::new();
    let share = format!("{}:/mnt/share:ro", f.dir.join("share").display());
    f.ok(&[
        "create",
        "m1",
        "--disk",
        "host",
        "--storage",
        "1",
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
    assert_eq!(listed[0]["disks"], serde_json::json!(["host"]));
    assert!(f.ok(&["ls"]).contains("thread=fix-it"));
    assert!(!f.cli(&["create", "m1", "--disk", "host"]).status.success());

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
    let disk = f.dir.join("home/krun/machines/m1/disk.ext4");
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
    assert!(!f.cli(&["status", "m1"]).status.success());
    assert_eq!(f.ok(&["ls", "--json"]), "[]\n");
}

#[test]
fn a_machine_made_with_a_network_policy_starts_with_it_and_its_caching_ca() {
    if !root() {
        eprintln!("skipped: needs root (see the top of vm/cli/tests/machine.rs)");
        return;
    }
    let f = Fixture::new();
    let bad = f.dir.join("bad.json");
    fs::write(&bad, r#"{"routes": [{"host": "x.example"}]}"#).unwrap();
    let refused = f.cli(&["create", "m2", "--disk", "host", "--network"]);
    assert!(!refused.status.success());
    let refused = f.cli(&[
        "create",
        "m2",
        "--disk",
        "host",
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
        "host",
        "--storage",
        "1",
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
