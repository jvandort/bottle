//! bottle-runner with machines out of a VM and without root: a machine's boot is a stand-in running
//! bottle-agent on the machine's socket, here, so its files are this machine's.

use std::fs;
use std::path::{Path, PathBuf};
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

pub struct Fixture {
    pub dir: PathBuf,
}

impl Fixture {
    pub fn new(tag: &str) -> Fixture {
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

    pub fn command(&self, args: &[&str]) -> Command {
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

    pub fn cli(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    pub fn ok(&self, args: &[&str]) -> String {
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
        let machines = fs::read_dir(self.dir.join("home/krun/machines"));
        for machine in machines.into_iter().flatten().flatten() {
            let name = machine.file_name().into_string().unwrap();
            let _ = self.cli(&["delete", &name, "-f"]);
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
