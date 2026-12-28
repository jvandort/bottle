//! Archiving a paused thread: fix-it, with a branch the agent pushed, fetched and checked out by
//! you; then archived, and unarchived.

mod harness;

use harness::{Bottle, git_in};

fn archiving() -> Bottle {
    let f = Bottle::new();
    f.ok(&["new", "fix-it"]);
    let tree = git_in(&f.repo, &["rev-parse", "HEAD^{tree}"]);
    let pushed = f.git(&[
        "-C",
        &f.repo.display().to_string(),
        "commit-tree",
        &tree,
        "-p",
        "HEAD",
        "-m",
        "agent work",
    ]);
    git_in(
        &f.repo,
        &[
            "update-ref",
            "refs/namespaces/fix-it-out/refs/heads/genie/fix-it-1",
            &pushed,
        ],
    );
    f.git(&[
        "-C",
        &f.repo.display().to_string(),
        "fetch",
        "-q",
        "bottle/fix-it",
    ]);
    git_in(&f.repo, &["switch", "-q", "genie/fix-it-1"]);
    f
}

fn archived() -> Bottle {
    let f = archiving();
    f.ok(&["pause", "fix-it"]);
    assert!(
        f.ok(&["archive", "fix-it"])
            .contains("Archived thread fix-it. Bring it back with: bottle unarchive fix-it")
    );
    f
}

fn refs(f: &Bottle, prefix: &str) -> Vec<String> {
    git_in(&f.repo, &["for-each-ref", "--format=%(refname)", prefix])
        .lines()
        .map(String::from)
        .collect()
}

#[test]
fn a_thread_with_a_bottle_is_paused_first() {
    let f = archiving();
    let out = f.bottle(&["archive", "fix-it"]);
    assert_ne!(out.code, 0);
    assert!(
        out.stderr.contains("only a paused thread"),
        "{}",
        out.stderr
    );
    assert!(out.stderr.contains("bottle pause fix-it"), "{}", out.stderr);
    assert_eq!(git_in(&f.repo, &["remote"]), "bottle/fix-it");
    assert_eq!(f.threads(), ["fix-it"]);
}

#[test]
fn on_a_terminal_one_with_a_bottle_is_paused_first_if_you_say_so() {
    let f = archiving();
    let asked: &[u8] = b"Pause it first, asking its agent to get ready? [y/N] ";
    let (code, out) = f.on_terminal(&["archive", "fix-it"], &[(asked, b"n\r")]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("Not archived."), "{out}");
    assert_eq!(f.machine("fix-it")["state"], "running");
    assert_eq!(f.threads(), ["fix-it"]);
    let (code, out) = f.on_terminal(&["archive", "fix-it"], &[(asked, b"y\r")]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("Archived thread fix-it"), "{out}");
    assert!(f.threads().is_empty());
    assert_eq!(f.table("ARCHIVED")[0]["ARCHIVED"], "fix-it");
}

#[test]
fn deleting_it_by_name_deletes_it() {
    let f = archived();
    // On a terminal, told what it loses, and its name typed.
    let (code, out) = f.on_terminal(
        &["delete", "fix-it"],
        &[(b"Type fix-it to delete it: ", b"fix-it\r")],
    );
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("Deleting fix-it loses nothing"), "{out}");
    assert!(out.contains("Deleted thread fix-it"), "{out}");
    assert!(refs(&f, "refs/namespaces/fix-it-out/").is_empty());
    assert!(f.table("ARCHIVED").is_empty());
    // Its name's free again.
    f.ok(&["new", "fix-it"]);
}

#[test]
fn deleting_it_with_yes_deletes_it() {
    let f = archived();
    assert!(
        f.ok(&["delete", "fix-it", "--yes"])
            .contains("Deleted thread fix-it")
    );
    assert!(f.table("ARCHIVED").is_empty());
}

#[test]
fn a_name_no_thread_has_lists_the_archived_ones_too() {
    let f = archived();
    f.ok(&["new", "other"]);
    let out = f.bottle(&["delete", "fix-iy", "--yes"]);
    assert_ne!(out.code, 0);
    assert!(
        out.stderr.contains("(threads: other; archived: fix-it)"),
        "{}",
        out.stderr
    );
}

#[test]
fn its_remote_goes_and_its_lane_stays() {
    let f = archived();
    assert_eq!(git_in(&f.repo, &["remote"]), "");
    assert!(refs(&f, "refs/remotes/").is_empty());
    assert_eq!(
        refs(&f, "refs/namespaces/fix-it-out/"),
        ["refs/namespaces/fix-it-out/refs/heads/genie/fix-it-1"]
    );
    // Its snapshot and notes are kept.
    assert!(f.thread_dir("fix-it").join("notes").exists());
}

#[test]
fn nothing_reaches_it_by_name() {
    let f = archived();
    assert!(f.threads().is_empty());
    for args in [
        &["claude", "fix-it"][..],
        &["shell", "fix-it"],
        &["pause", "fix-it"],
        &["rename", "fix-it", "sort-it"],
        &["archive", "fix-it"],
        &["configure", "fix-it"],
    ] {
        let out = f.bottle(args);
        assert_ne!(out.code, 0, "{args:?}");
        assert!(
            out.stderr.contains("bottle unarchive fix-it"),
            "{args:?}: {}",
            out.stderr
        );
    }
    assert!(f.thread_dir("fix-it").exists());
}

#[test]
fn its_name_cant_be_taken() {
    let f = archived();
    f.ok(&["new", "other"]);
    f.ok(&["pause", "other"]);
    for args in [&["new", "fix-it"][..], &["rename", "other", "fix-it"]] {
        let out = f.bottle(args);
        assert_ne!(out.code, 0, "{args:?}");
        assert!(
            out.stderr.contains("there's an archived thread fix-it"),
            "{args:?}: {}",
            out.stderr
        );
    }
}

#[test]
fn the_menu_lists_it_last() {
    let f = archived();
    f.ok(&["new", "other"]);
    let out = f.ok(&[]);
    // A table's row: the size of the snapshot it keeps, of what only it holds in git (the agent's
    // commit: your genie/fix-it-1 at it, checked out or not, goes with it), and of its notes, and
    // when it was archived.
    let rows = f.table("ARCHIVED");
    assert_eq!(rows.len(), 1, "{out}");
    let row = &rows[0];
    assert_eq!(row["ARCHIVED"], "fix-it", "{row:?}");
    assert!(row["SNAPSHOT"].ends_with('K'), "{row:?}");
    assert!(row["GIT"].ends_with('B') && row["GIT"] != "0B", "{row:?}");
    assert!(row["NOTES"].ends_with('K'), "{row:?}");
    assert_eq!(row["SINCE"], "just now", "{row:?}");
    assert_eq!(f.threads(), ["other"]);
    assert!(
        out.find("THREAD\t").unwrap() < out.find("ARCHIVED\t").unwrap(),
        "{out}"
    );
    // Not among what deleted threads left, though it has notes and no thread by its name.
    assert!(!out.contains("Left by deleted threads"), "{out}");
}

#[test]
fn unarchiving_gives_back_its_remote_and_your_upstream() {
    let f = archived();
    let upstream = [
        "for-each-ref",
        "--format=%(upstream)",
        "refs/heads/genie/fix-it-1",
    ];
    assert_eq!(git_in(&f.repo, &upstream), "");
    assert!(
        f.ok(&["unarchive", "fix-it"])
            .contains("Unarchived thread fix-it")
    );
    assert_eq!(git_in(&f.repo, &["remote"]), "bottle/fix-it");
    assert_eq!(
        git_in(
            &f.repo,
            &["rev-parse", "--abbrev-ref", "genie/fix-it-1@{upstream}"]
        ),
        "bottle/fix-it/genie/fix-it-1"
    );
    assert_eq!(f.threads(), ["fix-it"]);
    // Paused, as it was: it resumes.
    f.ok(&["shell", "fix-it"]);
    assert_eq!(f.machine("fix-it")["state"], "running");
    let out = f.bottle(&["unarchive", "fix-it"]);
    assert!(
        out.stderr.contains("no archived thread named"),
        "{}",
        out.stderr
    );
}

/// Archived while something else waits its turn, a thread is left alone by it; and archiving waits its
/// own. The lock is held here as whatever's being done to the thread would.
#[test]
fn archiving_and_what_else_is_done_to_a_thread_take_turns() {
    use std::io::Write;
    let f = archived();
    // Each save is a slot of its own.
    let record = || {
        harness::current_slot(&f.thread_dir("fix-it"))
            .unwrap()
            .join("thread.json")
    };
    let as_archived = std::fs::read(record()).unwrap();
    f.ok(&["unarchive", "fix-it"]);
    let as_paused = std::fs::read(record()).unwrap();
    let held = |command: &[&str], meanwhile: &dyn Fn()| {
        let lock = std::fs::File::create(f.thread_dir("fix-it").join("lock")).unwrap();
        lock.lock().unwrap();
        (&lock).write_all(b"changed").unwrap();
        std::thread::scope(|scope| {
            let run = scope.spawn(|| f.bottle(command));
            std::thread::sleep(std::time::Duration::from_secs(1));
            assert!(!run.is_finished());
            meanwhile();
            drop(lock);
            run.join().unwrap()
        })
    };
    let waited = "Thread fix-it is being changed: waiting for that to finish";
    for command in ["start", "archive"] {
        let out = held(&[command, "fix-it"], &|| {
            std::fs::write(record(), &as_archived).unwrap()
        });
        assert_ne!(out.code, 0);
        assert!(
            out.stderr.contains(waited) && out.stderr.contains("thread fix-it is archived; "),
            "{}",
            out.stderr
        );
        assert_eq!(std::fs::read(record()).unwrap(), as_archived);
        std::fs::write(record(), &as_paused).unwrap();
    }
    let out = held(&["archive", "fix-it"], &|| ());
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(out.stderr.contains(waited), "{}", out.stderr);
}
