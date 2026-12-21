//! `bottle-vm cp`, end to end, out of a VM and without root: a machine's boot is a stand-in running
//! bottle-agent on the machine's socket, so exec, which cp is a shorthand for, reaches it.
//!
//! Linux only: bottle-agent is Linux's.
#![cfg(target_os = "linux")]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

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
        // An image: a store's stage, of nothing, which the stand-in boot never mounts.
        fs::create_dir_all(dir.join("store")).unwrap();
        fs::write(dir.join("store/s.ext4"), "").unwrap();
        fs::write(
            dir.join("store/s.json"),
            r#"{"lowers":[],"env":{},"entrypoint":null,"cmd":null,"labels":{}}"#,
        )
        .unwrap();
        Fixture { dir }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_bottle-vm"));
        command.args(args).envs(self.env());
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
    let image = f.dir.join("store/s.ext4").display().to_string();
    let work = f.dir.join("work");
    fs::create_dir_all(&work).unwrap();
    let workdir = work.display().to_string();
    for name in ["here", "there"] {
        f.ok(&[
            "create",
            name,
            "--image",
            &image,
            "--storage",
            "1",
            "--workdir",
            &workdir,
        ]);
    }
    // The stand-in boot runs bottle-agent here, so "in" either machine is this one's files: each
    // copies to a directory of its own under the workdir.
    let out = f.dir.join("out");
    fs::create_dir_all(out.join("tree/sub")).unwrap();
    fs::write(out.join("tree/sub/f"), "a file").unwrap();
    let tree = out.join("tree").display().to_string();
    f.ok(&["start", "here"]);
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

    f.ok(&["stop", "here"]);
    f.ok(&["stop", "there"]);
}
