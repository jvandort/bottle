//! Disks made, on others, labelled, listed, refused, and removed, out of a VM and without root. What
//! needs a machine that ran is bottle-runner's tests' (builds.rs).
//!
//! One home for all of it, as a home is a process's, so each test's machines and disks have names of
//! their own.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use bottle_vm::New;
use bottle_vm::disks;
static HOME: LazyLock<PathBuf> = LazyLock::new(|| {
    let dir = std::env::temp_dir().join(format!("bottle-disks-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("disks")).unwrap();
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

fn make(name: &str, disks: &[(&str, &str)]) -> Result<(), String> {
    LazyLock::force(&HOME);
    let new = New {
        disks: disks
            .iter()
            .map(|(d, t)| (d.to_string(), t.to_string()))
            .collect(),
        ..New::default()
    };
    bottle_vm::make(name, new).map_err(|e| e.to_string())
}

fn create(name: &str, parent: Option<&str>) -> Result<(), String> {
    LazyLock::force(&HOME);
    let labels = BTreeMap::from([("made".to_string(), "by a test".to_string())]);
    let held = bottle_vm::disk_store().lock().unwrap();
    held.create(name, 1, parent, labels, &disks::in_use().unwrap())
        .map_err(|e| e.to_string())
}

fn remove(disk: &str) -> Result<(), String> {
    let held = bottle_vm::disk_store().lock().unwrap();
    held.remove(disk, &disks::in_use().unwrap())
        .map_err(|e| e.to_string())
}

fn copy(from: &str, name: &str) -> Result<(), String> {
    let store = bottle_vm::disk_store();
    let (held, from) = (store.lock().unwrap(), store.reading(from).unwrap());
    held.copy(&from, name, &disks::in_use().unwrap())
        .map_err(|e| e.to_string())
}

#[test]
fn a_disk_on_another_is_on_its_chain_and_what_its_on_never_changes() {
    create("base", None).unwrap();
    create("feature", Some("base")).unwrap();
    create("root", Some("feature")).unwrap();
    let store = bottle_vm::disk_store();
    assert_eq!(store.chain("root").unwrap(), ["root", "feature", "base"]);
    let meta = store.meta("root").unwrap();
    assert_eq!(meta.labels["made"], "by a test");
    assert!(meta.created > 1_700_000_000_000);

    make("on-root", &[("root", "/")]).unwrap();
    // What it's on can't be mounted, grown or deleted: it'd change under what's on it.
    let said = make("on-base", &[("base", "/")]).unwrap_err();
    assert!(
        said.contains("disk base is disk feature's parent"),
        "{said}"
    );
    let said = store.lock().unwrap().grow("feature", 2);
    let said = said.unwrap_err().to_string();
    assert!(said.contains("never changes"), "{said}");
    assert!(
        remove("feature")
            .unwrap_err()
            .contains("is the parent of root")
    );
    // Nor what a machine has mounted, or made on it.
    assert_eq!(
        remove("root").unwrap_err(),
        "disk root is mounted by machine on-root: delete that first"
    );
    let said = create("on-mounted", Some("root")).unwrap_err();
    assert!(
        said.contains("disk root is mounted by machine on-root"),
        "{said}"
    );
    let said = make("again", &[("root", "/")]).unwrap_err();
    assert_eq!(said, "disk root is mounted by machine on-root");

    // A machine's disks outlive it.
    bottle_vm::delete_now("on-root", true).unwrap();
    assert!(store.exists("root"));
    for disk in ["root", "feature", "base"] {
        remove(disk).unwrap();
    }
    assert!(!HOME.join("disks/base.json").exists());
    assert_eq!(remove("base").unwrap_err(), "no disk base");
    assert_eq!(create("nowhere", Some("base")).unwrap_err(), "no disk base");
}

#[test]
fn a_machine_has_a_disk_at_its_root_and_only_that_one_is_on_others() {
    create("m-under", None).unwrap();
    create("m-root", Some("m-under")).unwrap();
    create("m-data", None).unwrap();
    assert_eq!(
        make("m", &[("m-data", "/data")]).unwrap_err(),
        "a machine needs a disk at /: --disk DISK:/"
    );
    let said = make("m", &[("m-data", "/"), ("m-root", "/data")]).unwrap_err();
    assert!(
        said.contains("only the disk at / can be on others"),
        "{said}"
    );
    let said = make(
        "m",
        &[("m-root", "/"), ("m-data", "/data"), ("m-data", "/more")],
    )
    .unwrap_err();
    assert!(said.contains("given twice"), "{said}");
    make("m", &[("m-root", "/"), ("m-data", "/data")]).unwrap();
    let mounted = disks::mounted().unwrap();
    assert_eq!(mounted["m-data"], ("m".to_string(), "/data".to_string()));
    assert_eq!(mounted["m-root"], ("m".to_string(), "/".to_string()));
    bottle_vm::delete_now("m", true).unwrap();
}

#[test]
fn a_copy_is_on_the_same_parent_without_labels() {
    create("c-under", None).unwrap();
    create("c-one", Some("c-under")).unwrap();
    let store = bottle_vm::disk_store();
    store
        .lock()
        .unwrap()
        .label("c-one", BTreeMap::from([("k".into(), "v".into())]), &[])
        .unwrap();
    copy("c-one", "c-two").unwrap();
    let meta = store.meta("c-two").unwrap();
    assert_eq!(meta.parent.as_deref(), Some("c-under"));
    assert_eq!(meta.labels, BTreeMap::new());
    store
        .lock()
        .unwrap()
        .label(
            "c-two",
            BTreeMap::from([("k".into(), "v".into()), ("l".into(), "w".into())]),
            &["k".into()],
        )
        .unwrap();
    assert_eq!(
        store.meta("c-two").unwrap().labels,
        BTreeMap::from([("l".into(), "w".into())])
    );
    assert_eq!(
        copy("c-one", "c-two").unwrap_err(),
        "there's a disk c-two already"
    );
    let held = store.lock().unwrap();
    let in_use = disks::in_use().unwrap();
    held.rename("c-two", "c-three", &in_use).unwrap();
    assert!(!store.exists("c-two") && store.meta("c-three").unwrap().labels["l"] == "w");
}

/// As the disk of a VM that was killed is: what's in it may be half written.
#[test]
fn a_disk_that_wasnt_left_clean_cant_be_a_parent() {
    create("unclean", None).unwrap();
    let disk = HOME.join("disks/unclean.ext4");
    let disk = fs::File::options().read(true).write(true).open(disk);
    let disk = disk.unwrap();
    // ext4's "the journal needs recovery", in the superblock's s_feature_incompat.
    let mut incompat = [0];
    disk.read_exact_at(&mut incompat, 1024 + 0x60).unwrap();
    disk.write_all_at(&[incompat[0] | 0x4], 1024 + 0x60)
        .unwrap();
    let said = create("on-unclean", Some("unclean")).unwrap_err();
    assert!(said.contains("disk unclean wasn't left clean"), "{said}");
    assert!(!bottle_vm::disk_store().exists("on-unclean"));
}

/// A layer's note, from before disks had parents, is what's known of it: its labels, and when it
/// was made.
#[test]
fn a_layers_note_from_before_is_what_is_known_of_it() {
    LazyLock::force(&HOME);
    let dir = HOME.join("disks");
    fs::write(dir.join("abc.json"), r#"{"labels":{"a":"b"},"made":7}"#).unwrap();
    fs::write(dir.join("abc.ext4"), "").unwrap();
    let meta = bottle_vm::disk_store().meta("abc").unwrap();
    assert_eq!(
        (meta.created, meta.labels["a"].as_str(), meta.parent),
        (7, "b", None)
    );
}

#[test]
fn a_machine_is_deleted_once_whatever_changes_it_is_done() {
    create("locked-root", None).unwrap();
    make("locked", &[("locked-root", "/")]).unwrap();
    let lock = HOME.join("krun/machines/.locked.lock");
    let held = fs::File::open(&lock).unwrap();
    held.lock().unwrap();
    let deleting = std::thread::spawn(|| bottle_vm::delete_now("locked", false).unwrap());
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(!deleting.is_finished());
    assert!(bottle_vm::is_machine("locked"));
    drop(held);
    deleting.join().unwrap();
    assert!(!bottle_vm::is_machine("locked"));
    assert!(!lock.exists());
}
