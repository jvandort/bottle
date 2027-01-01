//! Disks: disks of a thread's own, on its runner, kept through pauses, moved with it, and deleted
//! with it. Or, its runner off, left there for an attach to delete, if the user agrees to new ones.

mod harness;

use std::fs;
use std::path::PathBuf;

use harness::{Bottle, Runner};
use serde_json::Value;

/// A disk's directory, in a stand-in bottle-runner whose state is at `state`: what's on one made
/// empty. A machine has those it's given in its "volumes".
fn directory(state: &std::path::Path, name: &str) -> PathBuf {
    state.parent().unwrap().join("disks").join(name)
}

/// The disks made empty in a stand-in bottle-runner's `state` (not built, pulled, or a machine's
/// root), by name: each one's size in G.
fn sizes(state: &Value) -> Vec<(String, u64)> {
    let disks = state["disks"].as_array().into_iter().flatten();
    disks
        .filter(|d| d["parent"].is_null() && d["labels"].as_object().is_none_or(|l| l.is_empty()))
        .map(|d| {
            (
                d["name"].as_str().unwrap().into(),
                d["size_gib"].as_u64().unwrap(),
            )
        })
        .collect()
}

/// The thread's disks, as bottle keeps where each is: each one's path, name and runner.
fn placed(f: &Bottle, thread: &str) -> Vec<(String, String, String)> {
    let file = f.thread_dir(thread).join("disks.json");
    let Some(all) = harness::read_json(&file) else {
        return Vec::new();
    };
    all.as_array()
        .unwrap()
        .iter()
        .map(|v| {
            let s = |k: &str| v[k].as_str().unwrap().to_string();
            (s("path"), s("name"), s("runner"))
        })
        .collect()
}

fn local_state(f: &Bottle) -> PathBuf {
    PathBuf::from(f.get("FAKE_CLI_STATE").unwrap())
}

#[test]
fn a_thread_has_its_repos_disks_and_its_own_merged_by_path_kept_through_pauses() {
    let f = Bottle::new();
    f.ok(&["configure", "--disk", "/data:50G", "--disk", "/foo:20g"]);
    let shown = f.ok(&["configure"]);
    assert!(
        shown.contains("disks [/:64G, /data:50G, /foo:20G]"),
        "{shown}"
    );
    for (args, refused) in [
        (
            vec!["configure", "--disk", "/data"],
            "--disk takes PATH:SIZE",
        ),
        (
            vec!["configure", "--disk", "/etc:1G"],
            "a disk can't be at /etc",
        ),
        (
            vec!["configure", "--disk", "/workspace/x:1G"],
            "a thread's bottle has its checkouts at /workspace",
        ),
        (
            vec!["configure", "--no-disk", "/nope"],
            "there's no disk at /nope",
        ),
    ] {
        let out = f.bottle(&args);
        assert_ne!(out.code, 0);
        assert!(out.stderr.contains(refused), "{args:?}: {}", out.stderr);
    }

    f.ok(&["new", "t"]);
    let machine = f.machine("t");
    let given: Vec<&str> = machine["volumes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    let disks = placed(&f, "t");
    assert_eq!(
        disks.iter().map(|v| v.0.as_str()).collect::<Vec<_>>(),
        ["/data", "/foo"]
    );
    assert!(disks.iter().all(|v| v.2 == "local"));
    assert_eq!(
        given,
        [
            format!("{}:/data", disks[0].1),
            format!("{}:/foo", disks[1].1)
        ]
    );
    // What's written there is on it.
    f.ok(&["exec", "t", "--", "sh", "-c", "echo kept > /data/kept"]);
    let state = local_state(&f);
    assert_eq!(
        fs::read_to_string(directory(&state, &disks[0].1).join("kept")).unwrap(),
        "kept\n"
    );
    let table = f.table("THREAD");
    // Its bottle's root, 64G, and its own.
    assert_eq!(table[0]["DISK"], "5B/134G");

    // The thread's own, over the repo's by path; one the repo gives can't be taken away.
    let out = f.bottle(&["configure", "t", "--no-disk", "/data"]);
    assert!(
        out.stderr
            .contains("one the repo gives can't be taken away"),
        "{}",
        out.stderr
    );
    f.ok(&["pause", "t"]);
    assert_eq!(sizes(&harness::read_json(&state).unwrap()).len(), 2);
    let set = f.ok(&[
        "configure",
        "t",
        "--disk",
        "/data:100G",
        "--disk",
        "/bar:30G",
    ]);
    assert!(
        set.contains("disks [/:64G, /bar:30G (overridden), /data:100G (overridden), /foo:20G]"),
        "{set}"
    );
    f.ok(&["shell", "t"]);
    let disks = placed(&f, "t");
    assert_eq!(
        disks.iter().map(|v| v.0.as_str()).collect::<Vec<_>>(),
        ["/data", "/foo", "/bar"]
    );
    let mut all = sizes(&f.cli());
    all.sort_by_key(|(_, size)| *size);
    assert_eq!(all.iter().map(|v| v.1).collect::<Vec<_>>(), [20, 30, 100]);
    assert_eq!(f.table("THREAD")[0]["DISK"], "5B/214G");
    assert_eq!(
        fs::read_to_string(directory(&state, &disks[0].1).join("kept")).unwrap(),
        "kept\n"
    );

    // A disk only grows.
    f.ok(&["pause", "t"]);
    f.ok(&["configure", "t", "--disk", "/data:10G"]);
    let out = f.bottle(&["shell", "t"]);
    assert_ne!(out.code, 0);
    assert!(
        out.stderr
            .contains("thread t's disk /data is 100G, and a disk only grows"),
        "{}",
        out.stderr
    );
    // Taken from the spec, it's kept, but not given to the bottle.
    f.ok(&["configure", "t", "--no-disk", "/data", "--no-disk", "/bar"]);
    f.ok(&["configure", "--no-disk", "/data"]);
    f.ok(&["shell", "t"]);
    assert_eq!(f.machine("t")["volumes"].as_array().unwrap().len(), 1);
    assert_eq!(placed(&f, "t").len(), 3);
    // Given again, it has it back.
    f.ok(&["pause", "t"]);
    f.ok(&["configure", "--disk", "/data:100G"]);
    f.ok(&["shell", "t"]);
    assert!(
        f.machine("t")["volumes"]
            .as_array()
            .unwrap()
            .contains(&format!("{}:/data", disks[0].1).into())
    );

    // Renamed, it keeps them; deleted, they go.
    f.ok(&["pause", "t"]);
    f.ok(&["rename", "t", "u"]);
    assert_eq!(placed(&f, "u").len(), 3);
    f.ok(&["delete", "u", "--yes"]);
    assert!(sizes(&f.cli()).is_empty());
    assert!(!directory(&state, &disks[0].1).exists());
}

#[test]
fn a_disk_moves_with_its_thread_to_another_runner() {
    let mut f = Bottle::new();
    let box_ = f.add_runner("box");
    f.ok(&["configure", "--disk", "/data:50G"]);
    f.ok(&["new", "t"]);
    f.ok(&["exec", "t", "--", "sh", "-c", "echo kept > /data/kept"]);
    let (_, name, _) = placed(&f, "t").remove(0);
    f.ok(&["pause", "t"]);
    f.ok(&["shell", "t", "--runner", "box"]);
    assert_eq!(
        placed(&f, "t"),
        [("/data".into(), name.clone(), "box".into())]
    );
    assert!(sizes(&f.cli()).is_empty());
    assert_eq!(sizes(&box_.cli()), [(name.clone(), 50)]);
    assert_eq!(
        fs::read_to_string(directory(&box_.state_path(), &name).join("kept")).unwrap(),
        "kept\n"
    );
    assert!(
        box_.machine("t")["volumes"]
            .as_array()
            .unwrap()
            .contains(&format!("{name}:/data").into())
    );
    // A move cut short leaves it where it was, whole.
    f.ok(&["pause", "t"]);
    let out = f.with(
        &["shell", "t", "--runner", "local"],
        &[("FAKE_CLI_FAIL", "send")],
    );
    assert_ne!(out.code, 0);
    assert_eq!(placed(&f, "t")[0].2, "box");
    assert!(sizes(&f.cli()).is_empty());
    f.ok(&["shell", "t", "--runner", "local"]);
    assert_eq!(placed(&f, "t")[0].2, "local");
    assert!(sizes(&box_.cli()).is_empty());
}

/// A thread t on box with a disk at /data, with something on it, paused there.
fn on_box() -> (Bottle, Runner, String) {
    let mut f = Bottle::with_agent();
    let box_ = f.add_runner("box");
    f.ok(&["configure", "--disk", "/data:50G"]);
    f.ok(&["new", "t", "--runner", "box"]);
    let (_, name, _) = placed(&f, "t").remove(0);
    fs::write(directory(&box_.state_path(), &name).join("kept"), "kept\n").unwrap();
    (f, box_, name)
}

#[test]
fn resumed_elsewhere_with_its_runner_off_it_gets_new_ones_if_agreed_and_attaching_deletes_the_old()
{
    let (f, box_, old) = on_box();
    f.ok(&["pause", "t"]);
    box_.power(false);
    // Without a terminal to agree on, refused.
    let out = f.bottle(&["shell", "t", "--runner", "local"]);
    assert_ne!(out.code, 0);
    assert!(
        out.stderr
            .contains("thread t's disk /data is on runner box, which is off"),
        "{}",
        out.stderr
    );
    let (code, out) = f.on_terminal(
        &["agent", "t", "--runner", "local"],
        &[(b"to resume with new disks: ", b"no\r")],
    );
    assert_eq!(code, 1, "{out}");
    assert!(
        out.contains("not resumed: thread t's disks are on box, which is off"),
        "{out}"
    );
    assert_eq!(placed(&f, "t")[0].1, old);

    let (code, out) = f.on_terminal(
        &["agent", "t", "--runner", "local"],
        &[(b"to resume with new disks: ", b"t\r")],
    );
    assert_eq!(code, 0, "{out}");
    let (_, new, runner) = placed(&f, "t").remove(0);
    assert_ne!(new, old);
    assert_eq!(runner, "local");
    // box is detached, its old one to be deleted as it's attached, unasked.
    assert!(f.ok(&["runner", "ls"]).contains("detached"));
    box_.power(true);
    let out = f.ok(&["runner", "attach", "box"]);
    assert!(
        out.contains(&format!("Deleted disk {old}, left on box")),
        "{out}"
    );
    assert!(sizes(&box_.cli()).is_empty());
    // Nothing's left to delete the next time.
    assert!(!f.ok(&["runner", "attach", "box"]).contains("Deleted"));
}

#[test]
fn a_takeover_leaves_its_disks_with_its_bottle_and_gives_it_new_ones() {
    let (f, box_, old) = on_box();
    f.ok(&["pause", "t"]);
    f.ok(&["shell", "t", "--runner", "box"]);
    box_.power(false);
    let (code, out) = f.on_terminal(&["agent", "t"], &[(b"to take it over: ", b"t\r")]);
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains(
            "Its disks there are deleted with it, and it gets new ones on local, empty: /data."
        ),
        "{out}"
    );
    let (_, new, runner) = placed(&f, "t").remove(0);
    assert_ne!(new, old);
    assert_eq!(runner, "local");
    assert!(!directory(&local_state(&f), &new).join("kept").exists());
    box_.power(true);
    // Kept with the machine left there, which still has it, until that's deleted too.
    let (code, out) = f.on_terminal(&["runner", "attach", "box"], &[(b"[y/N] ", b"n\r")]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(sizes(&box_.cli()).len(), 1);
    let (code, out) = f.on_terminal(&["runner", "attach", "box"], &[(b"[y/N] ", b"y\r")]);
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains(&format!("Deleted disk {old}, left on box")),
        "{out}"
    );
    assert!(sizes(&box_.cli()).is_empty());
}

#[test]
fn a_thread_deleted_with_its_runner_off_leaves_its_disks_for_an_attach_to_delete() {
    let (f, box_, old) = on_box();
    f.ok(&["pause", "t"]);
    box_.power(false);
    let out = f.ok(&["delete", "t", "--yes"]);
    assert!(out.contains("Deleted thread t"), "{out}");
    assert_eq!(sizes(&box_.cli()).len(), 1);
    box_.power(true);
    let out = f.ok(&["runner", "attach", "box"]);
    assert!(
        out.contains(&format!("Deleted disk {old}, left on box")),
        "{out}"
    );
    assert!(sizes(&box_.cli()).is_empty());
}

#[test]
fn a_sidecar_has_disks_of_its_own() {
    let mut f = Bottle::new();
    let box_ = f.add_runner("box");
    f.ok(&["configure", "--disk", "/data:50G"]);
    f.ok(&[
        "sidecar",
        "configure",
        "--runner",
        "box",
        "--disk",
        "/cache:10G",
    ]);
    f.ok(&["new", "t"]);
    f.ok(&["sidecar", "add", "t"]);
    f.ok(&["pause", "t"]);
    f.ok(&["shell", "t"]);
    let disks = placed(&f, "t");
    assert_eq!(
        disks
            .iter()
            .map(|v| (v.0.as_str(), v.2.as_str()))
            .collect::<Vec<_>>(),
        [("/data", "local"), ("/cache", "box")]
    );
    let sidecar = box_.cli()["machines"]
        .as_object()
        .unwrap()
        .values()
        .next()
        .unwrap()["volumes"]
        .clone();
    assert_eq!(
        sidecar,
        serde_json::json!([format!("{}:/cache", disks[1].1)])
    );
    let row = &f.table("THREAD")[0];
    assert_eq!(row["DISK"], "0B/114G");
    assert!(row["SIDECAR"].ends_with(" 0B/74G"), "{}", row["SIDECAR"]);
    // Made again with the thread's next bottle, it has the same one.
    f.ok(&["pause", "t"]);
    f.ok(&["shell", "t"]);
    assert_eq!(placed(&f, "t"), disks);
    f.ok(&["delete", "t", "--yes"]);
    assert!(sizes(&box_.cli()).is_empty());
}

#[test]
fn a_move_whose_end_wasnt_saved_is_taken_as_it_is_or_dropped_if_its_out_of_date() {
    let mut f = Bottle::new();
    let box_ = f.add_runner("box");
    f.ok(&["configure", "--disk", "/data:50G"]);
    f.ok(&["new", "t"]);
    let (_, name, _) = placed(&f, "t").remove(0);
    f.ok(&["pause", "t"]);
    // As a move leaves it that copied the disk to box but couldn't say so.
    let pretend_copied = || {
        let mut state = box_.cli();
        state["disks"].as_array_mut().unwrap().push(
            serde_json::json!({"name": name, "size_gib": 50, "labels": {}, "created": 1, "used": 0}),
        );
        harness::write_json(&box_.state_path(), &state);
        let dir = directory(&box_.state_path(), &name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("copied"), "yes\n").unwrap();
        let file = f.thread_dir("t").join("disks.json");
        let mut all = harness::read_json(&file).unwrap();
        all[0]["moving"] = "box".into();
        harness::write_json(&file, &all);
    };
    // Used here again first, the copy on box is out of date, and dropped.
    pretend_copied();
    f.ok(&["shell", "t"]);
    assert!(sizes(&box_.cli()).is_empty());
    assert!(
        harness::read_json(&f.thread_dir("t").join("disks.json")).unwrap()[0]
            .get("moving")
            .is_none()
    );
    // Moved there next, it's taken as it is, not sent again.
    f.ok(&["pause", "t"]);
    pretend_copied();
    let sends = f.calls("disk").len();
    f.ok(&["shell", "t", "--runner", "box"]);
    assert_eq!(placed(&f, "t")[0].2, "box");
    assert_eq!(f.calls("disk").iter().filter(|c| c[1] == "send").count(), 0);
    assert!(f.calls("disk").len() > sends); // its copy here, deleted
    assert!(directory(&box_.state_path(), &name).join("copied").exists());
    assert!(sizes(&f.cli()).is_empty());
}
