//! bottle-runner's `vm cp`, end to end, out of a VM and without root: a machine's boot is a stand-in running
//! bottle-agent on the machine's socket, so what cp runs in a machine reaches it.
//!
//! Linux only: bottle-agent is Linux's.
#![cfg(target_os = "linux")]

mod unbooted;

use std::fs;
use std::process::Stdio;
use std::thread;
use std::time::{Duration, Instant};

use unbooted::Fixture;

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
