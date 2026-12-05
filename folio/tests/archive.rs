//! Archiving a paused thread: fix-it, with a branch the agent pushed, fetched and checked out by
//! you; then archived, and unarchived.

mod harness;

use harness::{Folio, git_in};

fn archiving() -> Folio {
    let f = Folio::new();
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

fn archived() -> Folio {
    let f = archiving();
    f.ok(&["pause", "fix-it"]);
    assert!(
        f.ok(&["archive", "fix-it"])
            .contains("Archived thread fix-it. Bring it back with: folio unarchive fix-it")
    );
    f
}

fn refs(f: &Folio, prefix: &str) -> Vec<String> {
    git_in(&f.repo, &["for-each-ref", "--format=%(refname)", prefix])
        .lines()
        .map(String::from)
        .collect()
}

#[test]
fn a_thread_with_a_bottle_is_paused_first() {
    let f = archiving();
    let out = f.folio(&["archive", "fix-it"]);
    assert_ne!(out.code, 0);
    assert!(
        out.stderr.contains("only a paused thread"),
        "{}",
        out.stderr
    );
    assert!(out.stderr.contains("folio pause fix-it"), "{}", out.stderr);
    assert_eq!(git_in(&f.repo, &["remote"]), "bottle/fix-it");
    assert_eq!(f.threads(), ["fix-it"]);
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
        &["delete", "fix-it", "--yes"],
        &["archive", "fix-it"],
        &["configure", "fix-it"],
    ] {
        let out = f.folio(args);
        assert_ne!(out.code, 0, "{args:?}");
        assert!(
            out.stderr.contains("folio unarchive fix-it"),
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
        let out = f.folio(args);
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
    let out = f.folio(&["unarchive", "fix-it"]);
    assert!(
        out.stderr.contains("no archived thread named"),
        "{}",
        out.stderr
    );
}
