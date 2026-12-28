//! A thread's notes: a repo of its own in the thread's bottle directory, at /notes in its bottle.

mod harness;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use harness::{
    Bottle, GLOBAL_NOTES_ARCHIVE, NOTES_ARCHIVE, REPO_NOTES_ARCHIVE, current_slot, git_in,
};
use serde_json::json;

const GITIGNORE: &str = ".obsidian/\n.trash/\n";

fn started() -> Bottle {
    let f = Bottle::new();
    f.ok(&["new", "fix-it"]);
    f
}

fn notes(f: &Bottle, thread: &str) -> PathBuf {
    f.thread_dir(thread).join("notes")
}

/// The machine's checkout of /notes.
fn in_bottle(f: &Bottle) -> PathBuf {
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

/// fix-it deleted, having written its notes.
fn left_behind() -> Bottle {
    let f = started();
    f.commit(&notes(&f, "fix-it"), "what I learnt");
    f.ok(&["delete", "fix-it", "--yes"]);
    f
}

#[test]
fn bottle_notes_lists_what_deleted_threads_left_apart() {
    let f = left_behind();
    f.ok(&["new", "other"]);
    let out = f.ok(&[]);
    // Below the threads there are.
    let left = format!(
        "\t{}\nLeft by deleted threads\nproject\tfix-it\t",
        notes(&f, "other").display()
    );
    assert!(out.contains(&left), "{out}");
    assert!(
        out.contains(&format!(
            ", last written just now\t{}\n",
            notes(&f, "fix-it").display()
        )),
        "{out}"
    );
    assert_eq!(f.threads(), ["other"]);
}

#[test]
fn d_and_the_name_typed_deletes_them() {
    let f = left_behind();
    let (code, out) = f.on_terminal(
        &[],
        &[
            (b"Left by deleted threads", b"GD"),
            (b"Type fix-it to delete them: ", b"fix-it\r"),
            (b"Deleted", b"q"),
        ],
    );
    assert_eq!(code, 0, "{out}");
    assert!(!f.thread_dir("fix-it").exists());
    assert!(!f.ok(&[]).contains("Left by deleted threads"));
}

#[test]
fn d_and_another_name_keeps_them() {
    let f = left_behind();
    let (code, out) = f.on_terminal(
        &[],
        &[
            (b"Left by deleted threads", b"GD"),
            (b"Type fix-it to delete them: ", b"fix\r"),
            (b"Kept", b"q"),
        ],
    );
    assert_eq!(code, 0, "{out}");
    assert!(notes(&f, "fix-it").join(".git").exists());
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

/// The repo's notes, which its threads share.
fn repo_notes(f: &Bottle) -> PathBuf {
    f.home.join(f.key()).join("repo-notes")
}

/// The global notes, which every repo's threads share.
fn global_notes(f: &Bottle) -> PathBuf {
    f.home.join("global-notes")
}

/// A branch the agent pushed to its lane in a store of notes.
fn proposes(f: &Bottle, store: &Path, namespace: &str, branch: &str) -> String {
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
        (
            &mounts[2],
            "/repo-notes/project",
            &repo_notes,
            "fix-it".to_string(),
        ),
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
    fs::write(
        there.join("repo-notes/project").join("Draft.md"),
        "a gotcha\n",
    )
    .unwrap();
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
        fs::read_to_string(there.join("repo-notes/project").join("Draft.md")).unwrap(),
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
    let f = Bottle::new();
    let out = f.bottle(&["new", "repo-notes"]);
    assert_ne!(out.code, 0);
    assert!(
        out.stderr.contains("where the repo's notes are kept"),
        "{}",
        out.stderr
    );
    let f = started();
    f.ok(&["pause", "fix-it"]);
    let out = f.bottle(&["rename", "fix-it", "repo-notes"]);
    assert_ne!(out.code, 0);
    assert!(
        out.stderr.contains("where the repo's notes are kept"),
        "{}",
        out.stderr
    );
}

/// A commit by the agent adding `file`, off the store's main, pushed to the lane `namespace` as
/// `branch`: a proposal.
fn proposes_file(store: &Path, namespace: &str, branch: &str, file: &str) -> String {
    let index = store.join(".git/proposal-index");
    let with_index = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(store)
            .args(args)
            .env("GIT_INDEX_FILE", &index)
            // Never with the config of whoever runs the tests: theirs could sign the commit.
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "genie")
            .env("GIT_AUTHOR_EMAIL", "genie@bottle.host")
            .env("GIT_COMMITTER_NAME", "genie")
            .env("GIT_COMMITTER_EMAIL", "genie@bottle.host")
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    fs::write(
        store.join(".git/proposal"),
        format!("{file}, as the agent has it\n"),
    )
    .unwrap();
    let blob = with_index(&["hash-object", "-w", ".git/proposal"]);
    with_index(&["read-tree", "main"]);
    with_index(&[
        "update-index",
        "--add",
        "--cacheinfo",
        &format!("100644,{blob},{file}"),
    ]);
    let tree = with_index(&["write-tree"]);
    let commit = with_index(&[
        "commit-tree",
        &tree,
        "-p",
        "main",
        "-m",
        &format!("add {file}"),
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

/// fix-it proposing Build.md to the repo's notes, with curate to review it.
fn proposing() -> Bottle {
    let mut f = started();
    proposes_file(&repo_notes(&f), "fix-it-out", "genie/notes-1", "Build.md");
    f.set(
        "BOTTLE_CURATE",
        concat!(env!("CARGO_MANIFEST_DIR"), "/../bin/curate"),
    );
    f.set("GIT_PAGER", "cat");
    f
}

#[test]
fn bottle_notes_in_a_repo_lists_its_view() {
    let f = proposing();
    let out = f.ok(&[]);
    // A line each, its fields split by tabs, the threads' table's header before its rows.
    let start = format!(
        "global notes\nshared notes\t{}\t1 proposal to review\n\
         project\tfix-it\tgenie/notes-1\t1 file\nTHREAD\t",
        repo_notes(&f).display(),
    );
    assert!(out.starts_with(&start), "{out}");
    let rows = f.table("THREAD");
    assert_eq!(rows.len(), 1, "{out}");
    assert_eq!(rows[0]["THREAD"], "fix-it");
    assert_eq!(rows[0]["PATH"], notes(&f, "fix-it").display().to_string());
}

#[test]
fn bottle_notes_elsewhere_lists_the_global_view_each_repo_marked() {
    let f = proposing();
    proposes_file(
        &global_notes(&f),
        &format!("{}-fix-it-out", f.key()),
        "genie/notes-2",
        "Voice.md",
    );
    let out = f.ok_in(&f.tmp, &[]);
    assert_eq!(
        out,
        format!(
            "global notes\t{}\t1 proposal to review\nglobal\tproject/fix-it\tgenie/notes-2\t1 file\n\
             Repos\nproject\t1 proposal to review\n",
            global_notes(&f).display()
        )
    );
    // In the repo, its view says what waits in the global notes, and the global marks it.
    assert!(
        f.ok(&[])
            .starts_with("global notes\t1 proposal to review\n")
    );
}

#[test]
fn its_diff_then_yes_accepts_it_as_the_agents_and_takes_it_from_the_lane() {
    let f = proposing();
    let (code, out) = f.on_terminal(
        &[],
        &[
            (b"to review", b"ggjjd"),
            (
                b"Accept genie/notes-1 from fix-it into project's notes?",
                b"y\r",
            ),
            // One word: what ratatui draws, it draws without the blanks between.
            (b"Accepted", b"q"),
        ],
    );
    assert_eq!(code, 0, "{out}");
    // The diff was shown first, as git shows it, in color.
    assert!(out.contains("Build.md, as the agent has it"), "{out}");
    let store = repo_notes(&f);
    assert_eq!(
        git_in(&store, &["log", "-1", "--format=%an %s", "main"]),
        "genie add Build.md"
    );
    assert_eq!(
        git_in(&store, &["for-each-ref", "refs/namespaces/fix-it-out/"]),
        ""
    );
    assert!(f.ok(&[]).contains("no proposals"));
}

#[test]
fn its_diff_then_no_leaves_it() {
    let f = proposing();
    let (code, out) = f.on_terminal(
        &[],
        &[
            (b"to review", b"ggjjd"),
            (b"Accept genie/notes-1", b"n\r"),
            (b"Left", b"q"),
        ],
    );
    assert_eq!(code, 0, "{out}");
    assert!(f.ok(&[]).contains("genie/notes-1"));
}

#[test]
fn minus_goes_up_to_the_global_view_which_marks_the_repo_youre_in() {
    let f = proposing();
    let (code, out) = f.on_terminal(
        &[],
        &[
            (b"Notes \xc2\xb7 project", b"-"),
            (b"[current directory], 1 proposal to review", b"q"),
        ],
    );
    assert_eq!(code, 0, "{out}");
}

#[test]
fn a_repos_shared_notes_no_thread_has_made_are_there_to_open_and_made_then() {
    let f = started();
    fs::remove_dir_all(repo_notes(&f)).unwrap();
    // The global view still has the repo, and its view the shared notes.
    assert!(f.ok_in(&f.tmp, &[]).contains("Repos\nproject\n"));
    assert!(f.ok(&[]).contains(&format!(
        "shared notes\t{}\tno proposals\n",
        repo_notes(&f).display()
    )));
    let cd = f.tmp.join("cd");
    let (code, out) = f.on_terminal_in(
        None,
        &[],
        &[(b"proposals", b"ggj!")],
        &[("BOTTLE_CD_FILE", &cd.display().to_string())],
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        fs::read_to_string(&cd).unwrap(),
        repo_notes(&f).display().to_string()
    );
    assert!(git_in(&repo_notes(&f), &["log", "--format=%s"]).contains("The repo's notes"));
}

#[test]
fn a_threads_view_has_its_branches_newest_first_and_their_versions_folded() {
    let f = started();
    let repo = f.repo.display().to_string();
    let tree = git_in(&f.repo, &["rev-parse", "HEAD^{tree}"]);
    // Each a commit a second later than the last, so they're in order.
    let mut at = 1_700_000_000;
    let mut commit = |message: &str| {
        at += 1;
        let date = format!("@{at} +0000");
        let out = Command::new("git")
            .args([
                "-C",
                &repo,
                "commit-tree",
                &tree,
                "-p",
                "HEAD",
                "-m",
                message,
            ])
            .env("GIT_COMMITTER_DATE", &date)
            .env("GIT_AUTHOR_DATE", &date)
            .envs(f.env.iter().cloned())
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    let lane = |branch: &str| format!("refs/namespaces/fix-it-out/refs/heads/{branch}");
    let version =
        |branch: &str, n: u64| format!("refs/namespaces/fix-it-out/refs/versions/{branch}/{n}");
    let old = commit("what it was");
    git_in(&f.repo, &["update-ref", &version("genie/fix-it", 1), &old]);
    for branch in ["scratchpad", "genie/quoting", "genie/fix-it"] {
        let c = commit(branch);
        git_in(&f.repo, &["update-ref", &lane(branch), &c]);
    }
    // One the agent deleted: only its version.
    let gone = commit("deleted");
    git_in(&f.repo, &["update-ref", &version("genie/gone", 1), &gone]);
    let (code, out) = f.on_terminal(
        &[],
        &[
            (b"THREAD", b"G\r"),
            (b"scratchpad", b"za"),
            (b"version 1", b"q"),
        ],
    );
    assert_eq!(code, 0, "{out}");
    // Newest first, and no features.
    let order: Vec<usize> = ["genie/gone", "genie/fix-it", "genie/quoting", "scratchpad"]
        .iter()
        .map(|b| out.find(b).unwrap_or_else(|| panic!("{b} in {out}")))
        .collect();
    assert!(order.windows(2).all(|w| w[0] < w[1]), "{out}");
    assert!(!out.contains("No feature"), "{out}");
    assert!(out.contains("agent deleted it"), "{out}");
    // genie/gone, the first row, unfolded: its version, what it was. On the screen, as the row
    // around it may have been drawn already, and only what changed is written.
    let screen = harness::screen(&out);
    assert!(
        screen.iter().any(|row| row.contains(&gone[..12])),
        "{}",
        screen.join("\n")
    );
}

#[test]
fn r_renames_a_paused_thread_and_says_why_not_a_running_one() {
    let f = started();
    // Running: the thread is the last row.
    let (code, out) = f.on_terminal(
        &[],
        &[
            (b"THREAD", b"GR"),
            (b"Rename fix-it to", b"fixed\r"),
            (b"Press Enter", b"\r"),
            (b"THREAD", b"q"),
        ],
    );
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("pause it first"), "{out}");
    f.ok(&["pause", "fix-it"]);
    let (code, out) = f.on_terminal(
        &[],
        &[
            (b"THREAD", b"GR"),
            (b"Rename fix-it to", b"fixed\r"),
            (b"Renamed", b"q"),
        ],
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(f.threads(), ["fixed"]);
}

#[test]
fn p_pauses_a_thread_and_resumes_it_s_stops_it_a_archives_it_and_back_and_d_deletes_it() {
    let f = started();
    // Running: the thread is the last row. P pauses it.
    let (code, out) = f.on_terminal(&[], &[(b"THREAD", b"GP"), (b"Paused", b"q")]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(f.table("THREAD")[0]["STATE"], "paused");
    // Paused, P resumes it, as bottle start does.
    let (code, out) = f.on_terminal(&[], &[(b"THREAD", b"GP"), (b"Resumed", b"q")]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(f.machine("fix-it")["state"], "running");
    // S stops it, its bottle kept, and P resumes it from that too.
    let id = f.record("fix-it")["id"].clone();
    let (code, out) = f.on_terminal(&[], &[(b"THREAD", b"GS"), (b"Stopped", b"q")]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(f.machine("fix-it")["state"], "stopped");
    let (code, out) = f.on_terminal(&[], &[(b"THREAD", b"GP"), (b"Resumed", b"q")]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(f.machine("fix-it")["state"], "running");
    assert_eq!(f.record("fix-it")["id"], id);
    // A on a running one asks to pause it first.
    let (code, out) = f.on_terminal(
        &[],
        &[(b"THREAD", b"GA"), (b"[y/N] ", b"y\r"), (b"Archived", b"q")],
    );
    assert_eq!(code, 0, "{out}");
    assert!(f.threads().is_empty());
    // On its archived row, A brings it back, and on its own again, paused, archives it unasked.
    // The menu stays up for both, left only as it's quit.
    let (code, out) = f.on_terminal(
        &[],
        &[
            (b"ARCHIVED", b"GA"),
            (b"Unarchived", b"GA"),
            (b"Archived", b"GA"),
            (b"Unarchived", b"q"),
        ],
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(out.matches("\x1b[?1049l").count(), 1, "{out}");
    assert_eq!(f.threads(), ["fix-it"]);
    // D deletes it, once its name's typed.
    let (code, out) = f.on_terminal(
        &[],
        &[
            (b"THREAD", b"GD"),
            (b"Type fix-it to delete it: ", b"fix-it\r"),
            (b"Deleted", b"q"),
        ],
    );
    assert_eq!(code, 0, "{out}");
    assert!(f.threads().is_empty());
    assert!(f.table("ARCHIVED").is_empty());
}

#[test]
fn d_deletes_a_threads_branch_from_its_lane_not_the_agents_copy() {
    let f = started();
    let lane = |b: &str| format!("refs/namespaces/fix-it-out/refs/heads/{b}");
    // genie/fix-it-1 is all in main; genie/fix-it-2 has commits main hasn't.
    git_in(&f.repo, &["update-ref", &lane("genie/fix-it-1"), "HEAD"]);
    fs::write(f.repo.join("more.txt"), "more\n").unwrap();
    git_in(&f.repo, &["add", "more.txt"]);
    let more_tree = git_in(&f.repo, &["write-tree"]);
    git_in(&f.repo, &["reset", "-q", "HEAD", "more.txt"]);
    fs::remove_file(f.repo.join("more.txt")).unwrap();
    let repo = f.repo.display().to_string();
    let more = f.git(&[
        "-C",
        &repo,
        "commit-tree",
        &more_tree,
        "-p",
        "HEAD",
        "-m",
        "more",
    ]);
    // And another commit on it, so that once main has the first as another commit of its own,
    // it has one of genie/fix-it-2's two.
    fs::write(f.repo.join("extra.txt"), "extra\n").unwrap();
    git_in(&f.repo, &["add", "extra.txt"]);
    git_in(&f.repo, &["read-tree", "-m", &more_tree]);
    git_in(&f.repo, &["add", "extra.txt"]);
    let extra_tree = git_in(&f.repo, &["write-tree"]);
    git_in(&f.repo, &["read-tree", "HEAD"]);
    fs::remove_file(f.repo.join("extra.txt")).unwrap();
    let extra = f.git(&[
        "-C",
        &repo,
        "commit-tree",
        &extra_tree,
        "-p",
        &more,
        "-m",
        "extra",
    ]);
    git_in(&f.repo, &["update-ref", &lane("genie/fix-it-2"), &extra]);
    // Your lane: genie/fix-it-1 handed where the agent's is, which has it, and genie/fix-it-2
    // handed with a commit the agent's hasn't taken.
    let handed = |b: &str| format!("refs/namespaces/fix-it-in/refs/heads/{b}");
    git_in(&f.repo, &["update-ref", &handed("genie/fix-it-1"), "HEAD"]);
    let untaken = f.git(&[
        "-C",
        &repo,
        "commit-tree",
        &more_tree,
        "-p",
        "HEAD",
        "-m",
        "mine, untaken",
    ]);
    git_in(
        &f.repo,
        &["update-ref", &handed("genie/fix-it-2"), &untaken],
    );
    // Your own branches: one of its name at its head, one tracking it there, and one moved on.
    git_in(&f.repo, &["branch", "genie/fix-it-1"]);
    git_in(&f.repo, &["branch", "tracking"]);
    git_in(
        &f.repo,
        &[
            "update-ref",
            "refs/remotes/bottle/fix-it/genie/fix-it-1",
            "HEAD",
        ],
    );
    git_in(
        &f.repo,
        &[
            "branch",
            "--set-upstream-to=bottle/fix-it/genie/fix-it-1",
            "tracking",
        ],
    );
    git_in(&f.repo, &["branch", "moved-on", &more]);
    git_in(
        &f.repo,
        &[
            "branch",
            "--set-upstream-to=bottle/fix-it/genie/fix-it-1",
            "moved-on",
        ],
    );
    let workspace = f.workspace("fix-it");
    git_in(&workspace, &["branch", "genie/fix-it-1"]);
    let has = |r: &str| git_in(&f.repo, &["for-each-ref", r]).contains(r);
    // In main already: y deletes it. Newest first, it's the second.
    let (code, out) = f.on_terminal(
        &[],
        &[
            (b"THREAD", b"G\r"),
            (b"genie/fix-it-2", b"jD"),
            (b"[y/N]", b"y\r"),
            (b"Deleted", b"q"),
        ],
    );
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("and with it your lane's, and your genie/fix-it-1, tracking?"),
        "{out}"
    );
    assert!(!has(&lane("genie/fix-it-1")), "{out}");
    assert!(!has(&handed("genie/fix-it-1")), "{out}");
    // Your branches at its head go with it, your main (where it is too) and one moved on don't.
    let yours = git_in(
        &f.repo,
        &["for-each-ref", "--format=%(refname:short)", "refs/heads"],
    );
    assert_eq!(yours.lines().collect::<Vec<_>>(), ["main", "moved-on"]);
    // The agent's copy is the agent's, as curate's integrate leaves it.
    assert!(git_in(&workspace, &["branch", "--list", "genie/fix-it-1"]).contains("fix-it-1"));
    // Not in main: its name typed, or it stays. Told how much of it main has, as other commits.
    let again = f.git(&[
        "-C",
        &repo,
        "commit-tree",
        &more_tree,
        "-p",
        "HEAD",
        "-m",
        "more, again",
    ]);
    git_in(&f.repo, &["update-ref", "refs/heads/main", &again]);
    git_in(&f.repo, &["reset", "-q", "--hard"]);
    let (code, out) = f.on_terminal(
        &[],
        &[
            (b"THREAD", b"G\r"),
            (b"genie/fix-it-2", b"D"),
            (b"Type genie/fix-it-2 to delete it: ", b"no\r"),
            (b"Kept", b"D"),
            (b"Type genie/fix-it-2 to delete it: ", b"genie/fix-it-2\r"),
            // Yours has a commit nowhere else: asked apart, and no keeps it.
            (b"has 1 commit nowhere else. Delete it too? [y/N]", b"\r"),
            (b"Deleted", b"q"),
        ],
    );
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("it would change"), "{out}");
    assert!(
        out.contains("though 1 of its 2 commits is in main already"),
        "{out}"
    );
    assert!(!has(&lane("genie/fix-it-2")));
    // What you handed it that it hasn't taken is yours still.
    assert!(has(&handed("genie/fix-it-2")));
}

#[test]
fn bang_leaves_bottle_for_your_shell_to_move_to_the_notes() {
    let f = started();
    // The repo's shared notes, below the way up (the menu starts on its first thread). shell.sh's function names
    // the file to say where in, and moves your shell there once bottle's gone.
    let cd = f.tmp.join("cd");
    let (code, out) = f.on_terminal_in(
        None,
        &[],
        &[(b"proposals", b"ggj!")],
        &[("BOTTLE_CD_FILE", &cd.display().to_string())],
    );
    assert_eq!(code, 0, "{out}");
    assert!(out.contains(" cd there"), "{out}");
    assert_eq!(
        fs::read_to_string(&cd).unwrap(),
        repo_notes(&f).display().to_string()
    );
}

#[test]
fn bang_isnt_there_without_the_function_to_move_your_shell() {
    let f = started();
    let (code, out) = f.on_terminal(&[], &[(b"proposals", b"ggj!q")]);
    assert_eq!(code, 0, "{out}");
    assert!(!out.contains("cd there"), "{out}");
    assert!(!f.tmp.join("cd").exists());
}

#[test]
fn c_on_a_threads_branch_begins_its_review_from_a_base_you_pick_and_goes_back_to_it() {
    let mut f = started();
    f.set(
        "BOTTLE_CURATE",
        concat!(env!("CARGO_MANIFEST_DIR"), "/../bin/curate"),
    );
    // Two branches the agent pushed, the second stacked on the first.
    let repo = f.repo.display().to_string();
    let commit = |parent: &str, file: &str| {
        fs::write(f.repo.join(file), "more\n").unwrap();
        git_in(&f.repo, &["add", file]);
        let tree = git_in(&f.repo, &["write-tree"]);
        git_in(&f.repo, &["reset", "-q", "HEAD", file]);
        fs::remove_file(f.repo.join(file)).unwrap();
        f.git(&["-C", &repo, "commit-tree", &tree, "-p", parent, "-m", file])
    };
    let first = commit("HEAD", "first.txt");
    let second = commit(&first, "second.txt");
    for (branch, commit) in [("genie/fix-it-1", &first), ("genie/fix-it-2", &second)] {
        git_in(
            &f.repo,
            &[
                "update-ref",
                &format!("refs/namespaces/fix-it-out/refs/heads/{branch}"),
                commit,
            ],
        );
    }
    // curate asks where it starts, where it left main the best guess: one up is the branch it's
    // stacked on.
    let (code, out) = f.on_terminal(
        &[],
        &[
            (b"THREAD", b"G\r"),
            (b"genie/fix-it-2", b"c"),
            (b"starts at", b"k\r"),
        ],
    );
    assert_eq!(code, 0, "{out}");
    // bottle's gone, the review left to you, in the repo.
    assert!(
        out.contains(&format!("Reviewing genie/fix-it-2 from fix-it, in {repo}.")),
        "{out}"
    );
    assert_eq!(
        git_in(&f.repo, &["symbolic-ref", "--short", "HEAD"]),
        "curate/genie/fix-it-2"
    );
    // Its clean line starts where the branch under it ends: the second commit is all there is.
    assert_eq!(git_in(&f.repo, &["rev-parse", "HEAD"]), first, "{out}");
    // c again goes back to the review, nothing asked.
    let (code, out) = f.on_terminal(&[], &[(b"THREAD", b"G\r"), (b"genie/fix-it-2", b"c")]);
    assert_eq!(code, 0, "{out}");
    assert!(!out.contains("starts at"), "{out}");
}

#[test]
fn without_curate_c_checks_out_and_a_proposal_is_merged_and_deleted_by_git() {
    let mut f = proposing();
    f.set("BOTTLE_CURATE", "/nowhere/curate");
    let store = repo_notes(&f);
    let head = || git_in(&store, &["symbolic-ref", "--short", "HEAD"]);

    // Changes in the way are git's to refuse.
    fs::write(store.join("Build.md"), "mine\n").unwrap();
    let (code, out) = f.on_terminal(&[], &[(b"to review", b"ggjjc")]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("would be overwritten"), "{out}");
    assert_eq!(head(), "main");
    fs::remove_file(store.join("Build.md")).unwrap();

    // Checked out, twice: a new branch, then the one there.
    for _ in 0..2 {
        let (code, out) = f.on_terminal(&[], &[(b"to review", b"ggjjc")]);
        assert_eq!(code, 0, "{out}");
        assert!(out.contains("Checked out genie/notes-1"), "{out}");
        assert_eq!(head(), "genie/notes-1");
    }

    // Merged, with main moved on meanwhile, and gone from the lane.
    git_in(&store, &["switch", "-q", "main"]);
    f.commit(&store, "main moves on");
    git_in(&store, &["switch", "-q", "genie/notes-1"]);
    let (code, out) = f.on_terminal(
        &[],
        &[
            (b"to review", b"ggjjd"),
            (b"Accept genie/notes-1", b"y\r"),
            (b"Accepted", b"q"),
        ],
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(head(), "main");
    assert!(git_in(&store, &["show", "main:Build.md"]).contains("Build.md"));
    assert!(!f.ok(&[]).contains("genie/notes-1\t"));

    // And one's deleted, with your copy of it fetched.
    proposes_file(&store, "fix-it-out", "genie/notes-2", "Test.md");
    git_in(&store, &["fetch", "-q", "bottle/fix-it"]);
    let (code, out) = f.on_terminal(
        &[],
        &[
            (b"to review", b"ggjjD"),
            (b"to delete it", b"genie/notes-2\r"),
            (b"Deleted", b"q"),
        ],
    );
    assert_eq!(code, 0, "{out}");
    let lane = git_in(&store, &["for-each-ref", "refs/namespaces/fix-it-out"]);
    assert_eq!(lane, "");
}

#[test]
fn c_begins_its_review_in_curate_and_leaves_bottle_for_your_shell_to_move_there() {
    let f = proposing();
    // curate asks where it starts, where it left main the best guess.
    let cd = f.tmp.join("cd");
    let (code, out) = f.on_terminal_in(
        None,
        &[],
        &[(b"to review", b"ggjjc"), (b"starts at", b"\r")],
        &[("BOTTLE_CD_FILE", &cd.display().to_string())],
    );
    assert_eq!(code, 0, "{out}");
    let store = repo_notes(&f);
    // The review begun in the store, and bottle gone, for shell.sh's function to move you there.
    assert_eq!(
        fs::read_to_string(&cd).unwrap(),
        store.display().to_string()
    );
    assert_eq!(
        git_in(&store, &["symbolic-ref", "--short", "HEAD"]),
        "curate/genie/notes-1"
    );
    // Another is accepted meanwhile, the review under way paused, not ended.
    proposes_file(&store, "fix-it-out", "genie/notes-2", "Test.md");
    let (code, out) = f.on_terminal(
        &[],
        &[
            (b"to review", b"ggjjjd"),
            (b"Accept genie/notes-2", b"y\r"),
            (b"Accepted", b"q"),
        ],
    );
    assert_eq!(code, 0, "{out}");
    assert!(git_in(&store, &["show", "main:Test.md"]).contains("Test.md"));
    // c again goes back to the review begun, nothing asked.
    let (code, out) = f.on_terminal(&[], &[(b"to review", b"ggjjc")]);
    assert_eq!(code, 0, "{out}");
    assert!(!out.contains("starts at"), "{out}");
    // And it's accepted from there: the review gone back to, and finished.
    let (code, out) = f.on_terminal(
        &[],
        &[
            (b"to review", b"ggjjd"),
            (b"Accept genie/notes-1", b"y\r"),
            (b"Accepted", b"q"),
        ],
    );
    assert_eq!(code, 0, "{out}");
    assert!(!out.contains("starts at"), "{out}");
    assert_eq!(git_in(&store, &["symbolic-ref", "--short", "HEAD"]), "main");
}

/// curate, from this checkout, run in `dir`.
fn curate_in(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../bin/curate"))
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "curate {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn d_on_a_threads_branch_drops_its_review_and_whats_left_of_a_thread_is_the_repos() {
    let mut f = started();
    f.set(
        "BOTTLE_CURATE",
        concat!(env!("CARGO_MANIFEST_DIR"), "/../bin/curate"),
    );
    // The agent's genie/fix-it-1, a commit on main, fetched and read on your branch of it, and
    // reviewed in curate.
    let repo = f.repo.display().to_string();
    let tree = git_in(&f.repo, &["rev-parse", "HEAD^{tree}"]);
    let work = f.git(&[
        "-C",
        &repo,
        "commit-tree",
        &tree,
        "-p",
        "HEAD",
        "-m",
        "work",
    ]);
    let lane = "refs/namespaces/fix-it-out/refs/heads/genie/fix-it-1";
    git_in(&f.repo, &["update-ref", lane, &work]);
    f.git(&["-C", &repo, "fetch", "-q", "bottle/fix-it"]);
    git_in(&f.repo, &["switch", "-q", "genie/fix-it-1"]);
    curate_in(&f.repo, &["start", "--from", "main"]);
    curate_in(&f.repo, &["write"]);
    git_in(&f.repo, &["switch", "-q", "main"]);
    assert_eq!(
        curate_in(&f.repo, &["list", "--porcelain"]).lines().count(),
        1
    );
    // Its row says so, and D deletes it with your branch of it and its review.
    let (code, out) = f.on_terminal(
        &[],
        &[
            (b"THREAD", b"G\r"),
            (b"review", b"D"),
            (b"[y/N]", b"y\r"),
            (b"Deleted", b"q"),
        ],
    );
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("and with it your genie/fix-it-1, and its review in curate?"),
        "{out}"
    );
    assert_eq!(curate_in(&f.repo, &["list", "--porcelain"]), "");
    let heads = git_in(
        &f.repo,
        &["for-each-ref", "--format=%(refname:short)", "refs/heads"],
    );
    assert_eq!(heads, "main");
    // A branch of yours that tracked a thread deleted since is the repo's to show, left over.
    git_in(&f.repo, &["branch", "old"]);
    git_in(&f.repo, &["config", "branch.old.remote", "bottle/gone"]);
    git_in(
        &f.repo,
        &["config", "branch.old.merge", "refs/heads/genie/gone-1"],
    );
    let listed = f.ok(&[]);
    assert!(
        listed
            .contains("Left over\nold\t0B\tyour branch of gone's genie/gone-1, a thread no more\n"),
        "{listed}"
    );
    let (code, out) = f.on_terminal(
        &[],
        &[
            (b"Left over", b"GD"),
            (b"Delete old?", b"y\r"),
            (b"Deleted", b"q"),
        ],
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        git_in(
            &f.repo,
            &["for-each-ref", "--format=%(refname:short)", "refs/heads"]
        ),
        "main"
    );
    assert!(!f.ok(&[]).contains("Left over"));
}

#[test]
fn what_you_have_of_another_repos_thread_isnt_left_over_while_there_is_one() {
    let f = started();
    f.ok(&["pause", "fix-it"]);
    let tool = f.give_another_repo("fix-it");
    f.ok(&["shell", "fix-it"]);
    f.ok(&["pause", "fix-it"]);
    let live = format!("bottle/{}/fix-it", f.key());
    // In the other repo: a branch that tracks its lane there and one curate would name for it, and
    // the same of a thread there isn't.
    for (branch, remote) in [
        ("mine", live.clone()),
        ("old", format!("bottle/{}/gone", f.key())),
    ] {
        git_in(&tool, &["branch", branch]);
        git_in(
            &tool,
            &["config", &format!("branch.{branch}.remote"), &remote],
        );
        git_in(
            &tool,
            &[
                "config",
                &format!("branch.{branch}.merge"),
                "refs/heads/genie/x",
            ],
        );
    }
    let named = format!("genie/x@{live}");
    git_in(&tool, &["branch", &named]);
    let left = || {
        let listed = f.ok_in(&tool, &[]);
        let from = listed.lines().skip_while(|l| *l != "Left over").skip(1);
        from.map(String::from).collect::<Vec<_>>()
    };
    let name = f.key().rsplit_once('-').unwrap().0.to_string();
    let row = |branch: &str, thread: &str| {
        format!("{branch}\t0B\tyour branch of {name}/{thread}'s genie/x, a thread no more")
    };
    assert_eq!(left(), [row("old", "gone")]);
    // Archived, its remote there gone with that, it's still a thread.
    f.ok(&["archive", "fix-it"]);
    assert_eq!(git_in(&tool, &["remote"]).trim(), "");
    assert_eq!(left(), [row("old", "gone")]);
    // With its repo's record lost, what's there is all there is to say so.
    f.ok(&["unarchive", "fix-it"]);
    f.ok(&["shell", "fix-it"]);
    f.ok(&["pause", "fix-it"]);
    let record = f.home.join(f.key()).join("repo.json");
    let aside = record.with_extension("aside");
    fs::rename(&record, &aside).unwrap();
    assert_eq!(
        left(),
        [format!(
            "old\t0B\tyour branch of {}/gone's genie/x, a thread no more",
            f.key()
        )]
    );
    fs::rename(&aside, &record).unwrap();
    // Deleted, it's gone, and what you have of it is left over.
    f.ok(&["delete", "--yes", "fix-it"]);
    assert_eq!(left(), [row(&named, "fix-it"), row("old", "gone")]);
}

#[test]
fn d_deletes_a_branch_with_its_versions_and_one_the_agent_deleted() {
    let f = started();
    let lane = "refs/namespaces/fix-it-out/refs/heads/genie/fix-it";
    let versions = |branch: &str| {
        git_in(
            &f.repo,
            &[
                "for-each-ref",
                "--format=%(refname)",
                &format!("refs/namespaces/fix-it-out/refs/versions/{branch}/"),
            ],
        )
    };
    // All in main, rewritten once; and one the agent deleted, kept as its version, with a commit main
    // hasn't, which y deletes all the same.
    fs::write(f.repo.join("dropped.txt"), "dropped\n").unwrap();
    git_in(&f.repo, &["add", "dropped.txt"]);
    let tree = git_in(&f.repo, &["write-tree"]);
    git_in(&f.repo, &["rm", "-q", "-f", "dropped.txt"]);
    let as_someone = ["-c", "user.name=t", "-c", "user.email=t@t"];
    let commit = ["commit-tree", &tree, "-p", "HEAD", "-m", "dropped"];
    let only_there = git_in(&f.repo, &[&as_someone[..], &commit[..]].concat());
    git_in(&f.repo, &["update-ref", lane, "HEAD"]);
    git_in(
        &f.repo,
        &[
            "update-ref",
            "refs/namespaces/fix-it-out/refs/versions/genie/fix-it/1",
            "HEAD",
        ],
    );
    git_in(
        &f.repo,
        &[
            "update-ref",
            "refs/namespaces/fix-it-out/refs/versions/genie/gone/1",
            &only_there,
        ],
    );
    let (code, out) = f.on_terminal(
        &[],
        &[
            (b"THREAD", b"G\r"),
            (b"versions", b"/genie/gone\rD"),
            (
                b"The agent deleted genie/gone. Delete it for good? [y/N]",
                b"n\r",
            ),
            (b"Kept", b"D"),
            (b"Delete it for good? [y/N]", b"y\r"),
            (b"Deleted", b"/genie/fix-it\rD"),
            (b"[y/N]", b"y\r"),
            (b"No branches", b"q"),
        ],
    );
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("genie/gone has what main hasn't"), "{out}");
    assert_eq!(versions("genie/gone"), "", "{out}");
    assert_eq!(versions("genie/fix-it"), "", "{out}");
    assert_eq!(
        git_in(&f.repo, &["for-each-ref", "refs/namespaces/fix-it-out/"]),
        ""
    );
}

#[test]
fn an_archived_threads_branches_are_looked_at_and_deleted_but_not_reviewed() {
    let f = started();
    f.ok(&["pause", "fix-it"]);
    let lane = "refs/namespaces/fix-it-out/refs/heads/genie";
    for branch in ["one", "two"] {
        git_in(
            &f.repo,
            &["update-ref", &format!("{lane}/{branch}"), "HEAD"],
        );
    }
    f.ok(&["archive", "fix-it"]);
    let (code, out) = f.on_terminal(
        &[],
        &[
            (b"ARCHIVED", b"G\r"),
            // Neither Claude, nor curate's review, whose remote is put away.
            (b"(archived)", b"/genie/one\racD"),
            (b"[y/N]", b"y\r"),
            // Up again, on its row, to bring it back.
            (b"Deleted", b"-"),
            (b"ARCHIVED", b"A"),
            (b"Unarchived", b"q"),
        ],
    );
    assert_eq!(code, 0, "{out}");
    let left = git_in(
        &f.repo,
        &["for-each-ref", "--format=%(refname)", "refs/namespaces"],
    );
    assert_eq!(left.trim(), format!("{lane}/two"));
    assert_eq!(f.threads(), ["fix-it"]);
    // It was never brought up.
    assert_eq!(f.table("THREAD")[0]["STATE"], "paused");
}
