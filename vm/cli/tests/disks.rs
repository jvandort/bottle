//! Disks kept, listed, refused, and removed, out of a VM and without root. What needs a machine that
//! ran is bottle-runner's tests' (images.rs), as only images take it.
//!
//! One home for all of it, as a home is a process's, so each test's machines and disks have names of
//! their own.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use bottle_vm::disks::{self, Disk};
use bottle_vm::machine::{self, New};

static HOME: LazyLock<PathBuf> = LazyLock::new(|| {
    let dir = std::env::temp_dir().join(format!("bottle-disks-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("stages")).unwrap();
    // xtask's (test.rs), else the system's.
    let mke2fs = std::env::var("XTASK_MKE2FS").unwrap_or_else(|_| {
        ["/usr/sbin/mke2fs", "/sbin/mke2fs"]
            .into_iter()
            .find(|p| Path::new(p).exists())
            .unwrap_or("mke2fs")
            .into()
    });
    // SAFETY: every test waits for this before it does anything, so nothing reads the environment.
    unsafe {
        std::env::set_var("BOTTLE_VM_HOME", &dir);
        std::env::set_var("BOTTLE_MKE2FS", mke2fs);
    }
    dir
});

fn make(name: &str, disks: &[&str]) -> Result<(), String> {
    LazyLock::force(&HOME);
    let new = New {
        storage_gib: 1,
        disks: disks.iter().map(|d| d.to_string()).collect(),
        ..New::default()
    };
    machine::make(name, new).map_err(|e| e.to_string())
}

fn keep(machine: &str, disk: &str) -> Result<(), String> {
    let labels = BTreeMap::from([("made".to_string(), "by a test".to_string())]);
    disks::keep(machine, disk, labels).map_err(|e| e.to_string())
}

fn remove(disk: &str) -> Result<(), String> {
    disks::remove(disk).map_err(|e| e.to_string())
}

fn kept(disk: &str) -> Option<Disk> {
    LazyLock::force(&HOME);
    disks::kept().unwrap().into_iter().find(|d| d.name == disk)
}

#[test]
fn a_machines_disk_is_kept_with_its_labels_and_the_machine_is_gone() {
    make("keep", &[]).unwrap();
    keep("keep", "kept").unwrap();
    assert!(!machine::is_machine("keep"));
    let disk = kept("kept").unwrap();
    assert_eq!(disk.labels["made"], "by a test");
    assert!(!disk.used);
    assert!(disk.made > 1_700_000_000_000);

    // A name is one disk's: a machine whose disk can't have it is left as it was.
    make("keep", &[]).unwrap();
    assert_eq!(
        keep("keep", "kept").unwrap_err(),
        "there's a disk kept already"
    );
    keep("keep", "../kept").unwrap_err();
    assert!(machine::is_machine("keep"));
}

/// As the disk of a VM that was killed is: what's in it may be half written.
#[test]
fn a_disk_that_wasnt_left_clean_isnt_kept() {
    make("unclean", &[]).unwrap();
    let disk = HOME.join("krun/machines/unclean/disk.ext4");
    let disk = fs::File::options().read(true).write(true).open(disk);
    let disk = disk.unwrap();
    // ext4's "the journal needs recovery", in the superblock's s_feature_incompat.
    let mut incompat = [0];
    disk.read_exact_at(&mut incompat, 1024 + 0x60).unwrap();
    disk.write_all_at(&[incompat[0] | 0x4], 1024 + 0x60)
        .unwrap();
    let said = keep("unclean", "half-written").unwrap_err();
    assert!(said.contains("unclean's disk wasn't left clean"), "{said}");
    assert!(machine::is_machine("unclean"));
    assert!(kept("half-written").is_none());
}

#[test]
fn a_disk_a_machine_is_on_isnt_removed_until_the_machine_is_gone() {
    make("rm", &[]).unwrap();
    keep("rm", "one").unwrap();
    make("on", &["one"]).unwrap();
    // By its path, it's the same one.
    let path = HOME.join("stages/one.ext4").display().to_string();
    make("by-path", &[&path]).unwrap();
    assert!(kept("one").unwrap().used);
    for machine in ["on", "by-path"] {
        assert_eq!(remove("one").unwrap_err(), "a machine is on disk one");
        machine::delete_now(machine, true).unwrap();
    }
    // One that started as a copy of it doesn't need it.
    let copy = New {
        from: Some("one".into()),
        ..New::default()
    };
    machine::make("copy", copy).unwrap();
    remove("one").unwrap();
    assert!(kept("one").is_none());
    assert!(!HOME.join("stages/one.json").exists());
    assert_eq!(remove("one").unwrap_err(), "no disk one");
    assert_eq!(make("n", &["one"]).unwrap_err(), "no disk one");
}

/// bottle-vm built images, whose stages were kept as disks are, with more said of them, and named by
/// a machine's path to them.
#[test]
fn a_stage_from_when_bottle_vm_built_images_is_a_disk() {
    let stages = HOME.join("stages");
    let note =
        r#"{"lowers":["x"],"env":{"A":"1"},"entrypoint":null,"cmd":null,"labels":{"a":"b"}}"#;
    fs::write(stages.join("abc.json"), note).unwrap();
    fs::write(stages.join("abc.ext4"), "").unwrap();
    // The tags there were.
    fs::write(stages.join("tags.json"), "{}").unwrap();
    let disk = kept("abc").unwrap();
    assert_eq!((disk.made, disk.labels["a"].as_str()), (0, "b"));
    assert!(kept("tags").is_none());
}
