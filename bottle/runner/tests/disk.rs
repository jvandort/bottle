//! bottle-runner's disk commands, several at once and with machines, out of a VM and without root: a
//! disk isn't changed from under a machine, nor a machine made or started on one that's going.
//!
//! Linux only: bottle-agent is Linux's.
#![cfg(target_os = "linux")]

mod unbooted;

use std::fs::{self, File};
use std::io::Read;
use std::os::unix::fs::FileExt;
use std::process::Stdio;

use unbooted::Fixture;

#[test]
fn a_disk_is_listed_with_its_machine_and_kept_while_it_has_one() {
    let f = Fixture::new("l");
    f.ok(&["disk", "create", "under", "--size", "1"]);
    f.ok(&["disk", "create", "root", "--size", "1", "--parent", "under"]);
    f.ok(&["create", "m", "--disk", "root:/"]);
    let listed: serde_json::Value = serde_json::from_str(&f.ok(&["disk", "ls", "--json"])).unwrap();
    let (root, under) = (&listed[0], &listed[1]);
    assert_eq!(
        (&root["name"], &under["name"]),
        (&"root".into(), &"under".into())
    );
    assert_eq!(root["parent"], "under");
    assert_eq!(
        (&root["machine"], &root["target"]),
        (&"m".into(), &"/".into())
    );
    assert!(under.get("machine").is_none());
    let table = f.ok(&["disk", "ls"]);
    assert!(
        table.starts_with("NAME") && table.contains("m:/"),
        "{table}"
    );

    let refused = f.cli(&["disk", "rm", "root"]);
    assert_eq!(
        String::from_utf8_lossy(&refused.stderr),
        "bottle-runner: disk root is mounted by machine m: delete that first\n"
    );
    let usage = f.cli(&["disk", "mend", "root"]);
    assert!(String::from_utf8_lossy(&usage.stderr).contains("usage: bottle-runner disk create"));
    f.ok(&["delete", "m"]);
    f.ok(&["disk", "rm", "root", "under"]);
}

/// A machine made on a disk as it's deleted: one of them is refused, never neither.
#[test]
fn a_disk_isnt_deleted_as_a_machine_is_made_on_it() {
    let f = Fixture::new("r");
    for _ in 0..15 {
        f.ok(&["disk", "create", "d", "--size", "1"]);
        let start = |args: &[&str]| {
            let mut command = f.command(args);
            command.stderr(Stdio::null()).spawn().unwrap()
        };
        let mut made = start(&["create", "m", "--disk", "d:/"]);
        let mut removed = start(&["disk", "rm", "d"]);
        let made = made.wait().unwrap().success();
        let removed = removed.wait().unwrap().success();
        assert!(made != removed, "made: {made}, removed: {removed}");
        if made {
            f.ok(&["delete", "m"]);
            f.ok(&["disk", "rm", "d"]);
        }
    }
}

#[test]
fn a_label_set_as_others_are_isnt_lost() {
    let f = Fixture::new("s");
    f.ok(&["disk", "create", "d", "--size", "1"]);
    let labels: Vec<String> = (0..20).map(|n| format!("k{n}=v")).collect();
    let setting: Vec<_> = (labels.iter())
        .map(|l| f.command(&["disk", "label", "d", l]).spawn().unwrap())
        .collect();
    for mut set in setting {
        assert!(set.wait().unwrap().success());
    }
    let listed: serde_json::Value = serde_json::from_str(&f.ok(&["disk", "ls", "--json"])).unwrap();
    assert_eq!(listed[0]["labels"].as_object().unwrap().len(), 20);
}

#[test]
fn a_machine_doesnt_start_while_its_disk_is_sent_and_only_a_stopped_ones_is() {
    let f = Fixture::new("w");
    f.ok(&["disk", "create", "d", "--size", "1"]);
    // More than send buffers and a pipe hold, so it waits to be read.
    let disk = File::options()
        .write(true)
        .open(f.dir.join("home/disks/d.ext4"));
    disk.unwrap()
        .write_all_at(&vec![7; 8 << 20], 512 << 20)
        .unwrap();
    f.ok(&["create", "m", "--disk", "d:/"]);

    let mut sending = f
        .command(&["disk", "send", "d"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stream = vec![0; 1];
    let mut out = sending.stdout.take().unwrap();
    out.read_exact(&mut stream).unwrap();
    let refused = f.cli(&["start", "m"]);
    let said = String::from_utf8_lossy(&refused.stderr);
    assert!(said.contains("disk d is being copied or sent"), "{said}");
    assert_eq!(f.ok(&["status", "m"]), "created\n");
    // Nothing else waits for it.
    f.ok(&["disk", "create", "other", "--size", "1"]);
    f.ok(&["disk", "label", "d", "k=v"]);
    out.read_to_end(&mut stream).unwrap();
    assert!(sending.wait().unwrap().success());

    f.ok(&["start", "m"]);
    let refused = f.cli(&["disk", "send", "d"]);
    let said = String::from_utf8_lossy(&refused.stderr);
    assert!(said.contains("which is running: stop it first"), "{said}");
    f.ok(&["stop", "m"]);
    let path = f.dir.join("stream");
    fs::write(&path, stream).unwrap();
    let received = f
        .command(&["disk", "receive", "e"])
        .stdin(File::open(&path).unwrap())
        .status();
    assert!(received.unwrap().success());
}
