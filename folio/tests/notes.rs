//! A thread's notes: a repo of its own in the thread's folio directory, at /notes in its bottle.

mod harness;

use std::fs;
use std::path::{Path, PathBuf};

use harness::{
    Folio, GLOBAL_NOTES_ARCHIVE, NOTES_ARCHIVE, REPO_NOTES_ARCHIVE, current_slot, git_in,
};
use serde_json::json;

const GITIGNORE: &str = ".obsidian/\n.trash/\n";

fn started() -> Folio {
    let f = Folio::new();
    f.ok(&["new", "fix-it"]);
    f
}

fn notes(f: &Folio, thread: &str) -> PathBuf {
    f.thread_dir(thread).join("notes")
}

/// The machine's checkout of /notes.
fn in_bottle(f: &Folio) -> PathBuf {
    f.there("fix-it").join("notes")
}

#[test]
fn a_thread_starts_with_notes_of_its_own() {
    let f = started();
    let notes = notes(&f, "fix-it");
    assert_eq!(git_in(&notes, &["symbolic-ref", "--short", "HEAD"]), "main");
    assert_eq!(
        fs::read_to_string(notes.join(".gitignore")).unwrap(),
        GITIGNORE
    );
    assert!(notes.join(".obsidian").is_dir());
    let mount = f.record("fix-it")["mounts"][1].clone();
    assert_eq!(
        (&mount["path"], &mount["repo"]),
        (&json!("/notes"), &json!(notes))
    );
    assert_eq!(
        mount["remotes"],
        json!([{"name": "host", "fetch": "heads", "push": null},
               {"name": "agent", "fetch": "ns/notes-out", "push": "ns/notes-out"},
               {"name": "user", "fetch": "ns/notes-in", "push": null}])
    );
}

#[test]
fn your_copy_follows_the_agents_main() {
    // The agent pushes main to the notes repo's lane; your main tracks it, so bottle's follow
    // moves it.
    let f = started();
    let notes = notes(&f, "fix-it");
    assert_eq!(
        git_in(
            &notes,
            &["for-each-ref", "--format=%(upstream)", "refs/heads/main"]
        ),
        "refs/remotes/bottle/main"
    );
    assert_eq!(
        git_in(&notes, &["config", "remote.bottle.uploadpack"]),
        "git --namespace=notes-out upload-pack"
    );
}

#[test]
fn a_pause_keeps_whats_not_pushed_and_the_resume_brings_it_back() {
    let f = started();
    fs::write(in_bottle(&f).join("Lead.md"), "look at the cache\n").unwrap();
    f.ok(&["pause", "fix-it"]);
    assert!(
        current_slot(&f.thread_dir("fix-it"))
            .unwrap()
            .join(NOTES_ARCHIVE)
            .exists()
    );
    f.ok(&["shell", "fix-it"]);
    assert_eq!(
        fs::read_to_string(in_bottle(&f).join("Lead.md")).unwrap(),
        "look at the cache\n"
    );
    // Pointed at the new bottle's objects and remotes, wherever the old one had them.
    assert!(f.ran("fix-it").iter().any(|r| {
        let last = r.last().unwrap();
        last.contains("remote set-url") && last.contains("/notes")
    }));
}

#[test]
fn its_main_tracks_the_agents_lane_and_a_resume_sees_to_it() {
    let f = started();
    let tracked = || {
        std::process::Command::new("git")
            .arg("-C")
            .arg(in_bottle(&f))
            .args(["config", "branch.main.remote"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap()
    };
    assert_eq!(tracked(), "agent");
    // A snapshot from before it tracked anything.
    git_in(&in_bottle(&f), &["config", "--unset", "branch.main.remote"]);
    f.ok(&["pause", "fix-it"]);
    f.ok(&["shell", "fix-it"]);
    assert_eq!(tracked(), "agent");
}

#[test]
fn a_resume_of_a_snapshot_from_before_notes() {
    let f = started();
    f.ok(&["pause", "fix-it"]);
    fs::remove_file(
        current_slot(&f.thread_dir("fix-it"))
            .unwrap()
            .join(NOTES_ARCHIVE),
    )
    .unwrap();
    f.ok(&["shell", "fix-it"]);
    // Checked out afresh.
    assert!(in_bottle(&f).join(".gitignore").exists());
}

#[test]
fn delete_keeps_them_and_a_new_thread_of_the_name_finds_them() {
    let f = started();
    let notes = notes(&f, "fix-it");
    f.commit(&notes, "what I learnt");
    let kept = git_in(&notes, &["rev-parse", "HEAD"]);
    f.ok(&["delete", "fix-it", "--yes"]);
    assert_eq!(git_in(&notes, &["rev-parse", "HEAD"]), kept);
    f.ok(&["new", "fix-it"]);
    assert_eq!(git_in(&notes, &["rev-parse", "HEAD"]), kept);
    assert_eq!(f.record("fix-it")["mounts"][1]["repo"], json!(notes));
}

#[test]
fn delete_drops_notes_with_nothing_in_them() {
    let f = started();
    f.ok(&["delete", "fix-it", "--yes"]);
    assert!(!f.thread_dir("fix-it").exists());
    // Nor with only what Obsidian keeps, which they ignore.
    f.ok(&["new", "fix-it"]);
    let obsidian = notes(&f, "fix-it").join(".obsidian");
    fs::create_dir_all(&obsidian).unwrap();
    fs::write(obsidian.join("app.json"), "{}").unwrap();
    f.ok(&["delete", "fix-it", "--yes"]);
    assert!(!f.thread_dir("fix-it").exists());
    // A file never committed is kept.
    f.ok(&["new", "fix-it"]);
    fs::write(notes(&f, "fix-it").join("Draft.md"), "half a thought\n").unwrap();
    f.ok(&["delete", "fix-it", "--yes"]);
    assert!(notes(&f, "fix-it").join("Draft.md").exists());
}

#[test]
fn a_rename_takes_them_along() {
    let f = started();
    f.ok(&["pause", "fix-it"]);
    f.ok(&["rename", "fix-it", "sort-it"]);
    assert!(!notes(&f, "fix-it").exists());
    assert_eq!(
        git_in(&notes(&f, "sort-it"), &["symbolic-ref", "--short", "HEAD"]),
        "main"
    );
}

#[test]
fn folio_notes_opens_them() {
    let mut f = started();
    let (opener, log) = (f.tmp.join("open"), f.tmp.join("opened"));
    fs::write(
        &opener,
        format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >> {}\n", log.display()),
    )
    .unwrap();
    std::process::Command::new("chmod")
        .arg("+x")
        .arg(&opener)
        .status()
        .unwrap();
    f.set("FOLIO_OPEN", opener.display().to_string());
    let out = f.ok(&["notes", "fix-it"]);
    assert!(out.contains("Opened"), "{out}");
    let vaults = fs::read_to_string(f.tmp.join("obsidian.json")).unwrap();
    assert!(
        vaults.contains(
            &notes(&f, "fix-it")
                .canonicalize()
                .unwrap()
                .display()
                .to_string()
        ),
        "{vaults}"
    );
}

#[test]
fn no_notes_yet() {
    let f = started();
    let out = f.folio(&["notes", "other"]);
    assert_ne!(out.code, 0);
    assert!(out.stderr.contains("has no notes yet"), "{}", out.stderr);
}

/// The repo's notes, which its threads share.
fn repo_notes(f: &Folio) -> PathBuf {
    f.home.join(f.key()).join("repo-notes")
}

/// The global notes, which every repo's threads share.
fn global_notes(f: &Folio) -> PathBuf {
    f.home.join("global-notes")
}

/// A branch the agent pushed to its lane in a store of notes.
fn proposes(f: &Folio, store: &Path, namespace: &str, branch: &str) -> String {
    let tree = git_in(store, &["rev-parse", "HEAD^{tree}"]);
    let commit = f.git(&[
        "-C",
        &store.display().to_string(),
        "commit-tree",
        &tree,
        "-p",
        "HEAD",
        "-m",
        "a note",
    ]);
    git_in(
        store,
        &[
            "update-ref",
            &format!("refs/namespaces/{namespace}/refs/heads/{branch}"),
            &commit,
        ],
    );
    commit
}

#[test]
fn a_thread_shares_the_repos_notes_and_the_global() {
    let f = started();
    let (repo_notes, global_notes) = (repo_notes(&f), global_notes(&f));
    let key = f.key();
    let record = f.record("fix-it");
    let mounts = record["mounts"].as_array().unwrap();
    for (mount, path, store, ns) in [
        (&mounts[2], "/repo-notes", &repo_notes, "fix-it".to_string()),
        (
            &mounts[3],
            "/global-notes",
            &global_notes,
            format!("{key}-fix-it"),
        ),
    ] {
        assert_eq!(
            (&mount["path"], &mount["repo"]),
            (&json!(path), &json!(store))
        );
        assert_eq!(
            mount["remotes"],
            json!([{"name": "host", "fetch": "heads", "push": null},
                   {"name": "agent", "fetch": format!("ns/{ns}-out"), "push": format!("ns/{ns}-out")},
                   {"name": "user", "fetch": format!("ns/{ns}-in"), "push": null}])
        );
        assert_eq!(mount["branch"], "main");
        assert_eq!(
            fs::read_to_string(store.join(".gitignore")).unwrap(),
            GITIGNORE
        );
        // An index two threads each added a line to merges with both.
        assert_eq!(
            fs::read_to_string(store.join(".gitattributes")).unwrap(),
            "rules/index.md merge=union\n"
        );
    }
    // Yours to review: each thread's lane, a remote of its own, which curate deletes from.
    assert_eq!(
        git_in(&repo_notes, &["config", "remote.bottle/fix-it.uploadpack"]),
        "git --namespace=fix-it-out upload-pack"
    );
    let global_remote = format!("remote.bottle/{key}/fix-it");
    assert_eq!(
        git_in(
            &global_notes,
            &["config", &format!("{global_remote}.uploadpack")]
        ),
        format!("git --namespace={key}-fix-it-out upload-pack")
    );
    assert_eq!(
        git_in(
            &global_notes,
            &["config", &format!("{global_remote}.curateDelete")]
        ),
        "true"
    );
    // Your main is yours: nothing a thread pushes moves it.
    assert_eq!(
        git_in(
            &repo_notes,
            &["for-each-ref", "--format=%(upstream)", "refs/heads/main"]
        ),
        ""
    );
}

#[test]
fn threads_share_one_store_each_with_a_lane_of_its_own() {
    let f = started();
    f.commit(&repo_notes(&f), "approved");
    let approved = git_in(&repo_notes(&f), &["rev-parse", "HEAD"]);
    f.ok(&["new", "sort-it"]);
    // Found, not made again.
    assert_eq!(git_in(&repo_notes(&f), &["rev-parse", "HEAD"]), approved);
    let record = f.record("sort-it");
    assert_eq!(record["mounts"][2]["repo"], json!(repo_notes(&f)));
    assert_eq!(
        record["mounts"][2]["remotes"][1]["push"],
        json!("ns/sort-it-out")
    );
    for remote in ["bottle/fix-it", "bottle/sort-it"] {
        assert!(
            !git_in(
                &repo_notes(&f),
                &["config", &format!("remote.{remote}.url")]
            )
            .is_empty()
        );
    }
}

#[test]
fn a_pause_keeps_the_shared_notes_checkouts_too() {
    let f = started();
    let there = f.there("fix-it");
    fs::write(there.join("repo-notes").join("Draft.md"), "a gotcha\n").unwrap();
    fs::write(
        there.join("global-notes").join("Draft.md"),
        "a preference\n",
    )
    .unwrap();
    f.ok(&["pause", "fix-it"]);
    let slot = current_slot(&f.thread_dir("fix-it")).unwrap();
    assert!(slot.join(REPO_NOTES_ARCHIVE).exists() && slot.join(GLOBAL_NOTES_ARCHIVE).exists());
    f.ok(&["shell", "fix-it"]);
    let there = f.there("fix-it");
    assert_eq!(
        fs::read_to_string(there.join("repo-notes").join("Draft.md")).unwrap(),
        "a gotcha\n"
    );
    assert_eq!(
        fs::read_to_string(there.join("global-notes").join("Draft.md")).unwrap(),
        "a preference\n"
    );
}

#[test]
fn a_rename_moves_its_lanes_in_them() {
    let f = started();
    let key = f.key();
    let local = proposes(&f, &repo_notes(&f), "fix-it-out", "genie/notes-1");
    let global = proposes(
        &f,
        &global_notes(&f),
        &format!("{key}-fix-it-out"),
        "genie/notes-1",
    );
    f.ok(&["pause", "fix-it"]);
    f.ok(&["rename", "fix-it", "sort-it"]);
    assert_eq!(
        git_in(
            &repo_notes(&f),
            &[
                "rev-parse",
                "refs/namespaces/sort-it-out/refs/heads/genie/notes-1"
            ]
        ),
        local
    );
    assert_eq!(
        git_in(
            &global_notes(&f),
            &[
                "rev-parse",
                &format!("refs/namespaces/{key}-sort-it-out/refs/heads/genie/notes-1")
            ]
        ),
        global
    );
    assert_eq!(
        git_in(
            &repo_notes(&f),
            &["for-each-ref", "refs/namespaces/fix-it-out"]
        ),
        ""
    );
    assert_eq!(
        git_in(
            &repo_notes(&f),
            &["config", "remote.bottle/sort-it.uploadpack"]
        ),
        "git --namespace=sort-it-out upload-pack"
    );
    assert_eq!(
        git_in(
            &global_notes(&f),
            &["config", &format!("remote.bottle/{key}/sort-it.uploadpack")]
        ),
        format!("git --namespace={key}-sort-it-out upload-pack")
    );
}

#[test]
fn delete_keeps_what_it_proposed() {
    let f = started();
    let proposed = proposes(&f, &repo_notes(&f), "fix-it-out", "genie/notes-1");
    f.ok(&["delete", "fix-it", "--yes"]);
    assert_eq!(
        git_in(
            &repo_notes(&f),
            &[
                "rev-parse",
                "refs/namespaces/fix-it-out/refs/heads/genie/notes-1"
            ]
        ),
        proposed
    );
}

#[test]
fn no_thread_is_called_repo_notes() {
    let f = Folio::new();
    let out = f.folio(&["new", "repo-notes"]);
    assert_ne!(out.code, 0);
    assert!(
        out.stderr.contains("where the repo's notes are kept"),
        "{}",
        out.stderr
    );
    let f = started();
    f.ok(&["pause", "fix-it"]);
    let out = f.folio(&["rename", "fix-it", "repo-notes"]);
    assert_ne!(out.code, 0);
    assert!(
        out.stderr.contains("where the repo's notes are kept"),
        "{}",
        out.stderr
    );
}
