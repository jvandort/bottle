//! bottle-runner's `vm cp`, end to end, out of a VM and without root: a machine's boot is a stand-in running
//! bottle-agent on the machine's socket, so what cp runs in a machine reaches it.
//!
//! Linux only: bottle-agent is Linux's.
#![cfg(target_os = "linux")]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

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

/// boot's arguments taken, bottle-agent serving its socket in the VM's place.
const FAKE_BOOT: &str = r#"#!/usr/bin/env bash
while [ $# -gt 0 ]; do
  case "$1" in
    --network|--ca|--cpus|--mem|--size|--hostname|--console|--env|--mount|--run) shift 2 ;;
    --net-direct) shift ;;
    *) exec "$BOTTLE_TEST_AGENT" --unix "$1" ;;
  esac
done
"#;

struct Fixture {
    dir: PathBuf,
}

impl Fixture {
    fn new(tag: &str) -> Fixture {
        // Short: unix socket paths are.
        let dir = PathBuf::from(format!("/tmp/bc{tag}{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("boot"), FAKE_BOOT).unwrap();
        Command::new("chmod")
            .arg("+x")
            .arg(dir.join("boot"))
            .status()
            .unwrap();
        Fixture { dir }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = bottle_vm(args);
        command.envs(self.env());
        command
    }

    fn env(&self) -> Vec<(&'static str, PathBuf)> {
        // xtask's (test.rs), else the system's.
        let mke2fs = std::env::var("XTASK_MKE2FS").unwrap_or_else(|_| {
            ["/usr/sbin/mke2fs", "/sbin/mke2fs"]
                .into_iter()
                .find(|p| Path::new(p).exists())
                .unwrap_or("mke2fs")
                .into()
        });
        vec![
            ("BOTTLE_VM_HOME", self.dir.join("home")),
            ("BOTTLE_BOOT", self.dir.join("boot")),
            ("BOTTLE_TEST_AGENT", agent()),
            ("BOTTLE_MKE2FS", mke2fs.into()),
        ]
    }

    fn cli(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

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
        for machine in ["there", "here"] {
            let _ = self.cli(&["delete", machine, "-f"]);
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// bottle-agent, as `cargo xtask test` built it.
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

#[test]
fn cp_copies_into_out_of_and_between_machines() {
    let f = Fixture::new("c");
    let work = f.dir.join("work");
    fs::create_dir_all(&work).unwrap();
    let workdir = work.display().to_string();
    for name in ["here", "there"] {
        // Its root, which the stand-in boot never mounts.
        f.ok(&["disk", "create", name, "--size", "1"]);
        let root = format!("{name}:/");
        f.ok(&["create", name, "--disk", &root, "--workdir", &workdir]);
    }
    // The stand-in boot runs bottle-agent here, so "in" either machine is this one's files: each
    // copies to a directory of its own under the workdir.
    let out = f.dir.join("out");
    fs::create_dir_all(out.join("tree/sub")).unwrap();
    fs::write(out.join("tree/sub/f"), "a file").unwrap();
    let tree = out.join("tree").display().to_string();
    f.ok(&["start", "here"]);
    // Both must be running: cp starts neither.
    for (src, dst) in [
        (tree.as_str(), "there:b"),
        ("there:b", "here:a"),
        ("here:a", "there:b"),
    ] {
        let failed = f.cli(&["cp", src, dst]);
        assert!(!failed.status.success());
        assert!(String::from_utf8_lossy(&failed.stderr).contains("there isn't running"));
    }
    f.ok(&["start", "there"]);

    // In: started machines, relative to their workdir.
    fs::create_dir_all(work.join("a")).unwrap();
    // Where it went, absolute.
    let work_path = work.display().to_string();
    assert_eq!(
        f.ok(&["cp", &tree, "here:a"]),
        format!("here:{work_path}/a/tree\n")
    );
    assert_eq!(
        fs::read_to_string(work.join("a/tree/sub/f")).unwrap(),
        "a file"
    );
    // Between: from one machine to another.
    assert_eq!(
        f.ok(&["cp", "here:a/tree/sub", "there:b"]),
        format!("there:{work_path}/b\n")
    );
    assert_eq!(fs::read_to_string(work.join("b/f")).unwrap(), "a file");
    // Out: into a directory here, and as a name.
    let back = f.dir.join("back");
    fs::create_dir_all(&back).unwrap();
    let to = back.display().to_string();
    assert_eq!(f.ok(&["cp", "there:b/f", &to]), format!("{to}/f\n"));
    assert_eq!(
        f.ok(&["cp", "there:b/f", &format!("{to}/g")]),
        format!("{to}/g\n")
    );
    assert_eq!(fs::read_to_string(back.join("g")).unwrap(), "a file");
    assert_eq!(
        fs::read_dir(&back).unwrap().count(),
        2,
        "nothing left beside it"
    );

    // As a tar, on stdout and stdin: what another machine's cp, over ssh, makes or takes.
    let streamed = |src: &str, dst: &str| {
        let mut out = f
            .command(&["cp", src, "-"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let taken = f
            .command(&["cp", "-", dst])
            .stdin(out.stdout.take().unwrap())
            .output()
            .unwrap();
        assert!(out.wait().unwrap().success(), "cp {src} -");
        taken
    };
    let taken = streamed("there:b/f", &format!("{to}/h"));
    assert!(
        taken.status.success(),
        "{}",
        String::from_utf8_lossy(&taken.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&taken.stdout), format!("{to}/h\n"));
    assert_eq!(fs::read_to_string(back.join("h")).unwrap(), "a file");
    let taken = streamed(&tree, "here:c");
    assert_eq!(
        String::from_utf8_lossy(&taken.stdout),
        format!("here:{work_path}/c\n")
    );
    assert_eq!(fs::read_to_string(work.join("c/sub/f")).unwrap(), "a file");
    fs::remove_file(back.join("h")).unwrap();
    let failed = f.cli(&["cp", "-", "-"]);
    assert!(!failed.status.success());

    // Failures leave things as they were, saying why.
    let failed = f.cli(&["cp", "here:nope", &to]);
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("couldn't copy here:nope"));
    let failed = f.cli(&["cp", &tree, "here:a"]);
    assert!(String::from_utf8_lossy(&failed.stderr).contains("is a directory already"));
    assert!(!f.cli(&["cp", "x", "y"]).status.success());
    assert_eq!(fs::read_dir(&back).unwrap().count(), 2);

    // More than any pipe between holds, so each side waits for the other.
    let big: Vec<u8> = (0..5_000_000u32).map(|i| (i / 7) as u8).collect();
    fs::write(work.join("big"), &big).unwrap();
    f.ok(&["cp", "here:big", "there:big2"]);
    assert!(fs::read(work.join("big2")).unwrap() == big);
    let failed = f.cli(&["cp", "here:big", "there:none/big"]);
    assert!(!failed.status.success());

    // Interrupted, it leaves nothing in the machine.
    let into = work.join("into");
    fs::create_dir(&into).unwrap();
    let entries = || fs::read_dir(&into).unwrap().count();
    let mut copying = f
        .command(&["cp", "-", "here:into"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    until("it's unpacking", || entries() == 1);
    copying.kill().unwrap();
    copying.wait().unwrap();
    until("what it unpacked is removed", || entries() == 0);

    f.ok(&["stop", "here"]);
    f.ok(&["stop", "there"]);
}

/// Waits for `so`, which `what` says.
fn until(what: &str, so: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !so() {
        assert!(Instant::now() < deadline, "not in 10 seconds: {what}");
        thread::sleep(Duration::from_millis(20));
    }
}
