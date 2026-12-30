//! Pausing a thread (its agent asked to get ready, its bottle snapshotted, then deleted) and
//! resuming it (a new bottle, the snapshot restored), and deleting a paused one, on the stand-in
//! bottle-runner, whose machines' workspaces are real checkouts.

mod harness;

use std::fs;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use harness::{
    Bottle, CLAUDE_ARCHIVE, NOTES_ARCHIVE, SNAPSHOT, WORKSPACE_ARCHIVE, argv, current_slot, git_in,
    read_json, screen, workspace_out, write_json,
};
use serde_json::json;

fn started() -> Bottle {
    let f = Bottle::new();
    f.ok(&["new", "fix-it"]);
    f
}

fn ws(f: &Bottle, args: &[&str]) -> String {
    let workspace = f.workspace("fix-it").display().to_string();
    let mut all = vec!["-C", workspace.as_str()];
    all.extend(args);
    f.git(&all)
}

fn claude(f: &Bottle) -> PathBuf {
    f.there("fix-it").join("home/.claude")
}

fn slot(f: &Bottle) -> PathBuf {
    current_slot(&f.thread_dir("fix-it")).unwrap()
}

fn state(f: &Bottle) -> String {
    f.rows()["fix-it"][0].clone()
}

fn names(dir: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Every kind of state a workspace has, at once.
fn make_a_mess(f: &Bottle) {
    let workspace = f.workspace("fix-it");
    fs::write(workspace.join("tracked.txt"), "v1\n").unwrap();
    fs::write(workspace.join("gone.txt"), "doomed\n").unwrap();
    fs::write(workspace.join(".gitignore"), "build/\n").unwrap();
    ws(f, &["add", "."]);
    ws(f, &["switch", "-q", "-c", "genie/fix-it-1"]);
    ws(f, &["commit", "-q", "-m", "never pushed"]);
    fs::write(workspace.join("tracked.txt"), "stashed\n").unwrap();
    ws(f, &["stash", "-q"]);
    fs::write(workspace.join("tracked.txt"), "staged\n").unwrap();
    ws(f, &["add", "tracked.txt"]);
    fs::write(workspace.join("tracked.txt"), "unstaged\n").unwrap();
    fs::remove_file(workspace.join("gone.txt")).unwrap();
    fs::write(workspace.join("untracked.txt"), "new\n").unwrap();
    fs::create_dir_all(workspace.join("build")).unwrap();
    fs::write(workspace.join("build/out.bin"), "ignored").unwrap();
    let claude = claude(f);
    let transcript = claude.join("projects/-workspace");
    fs::create_dir_all(transcript.join("memory")).unwrap();
    fs::write(
        transcript.join("session.jsonl"),
        "{\"the\": \"conversation\"}\n",
    )
    .unwrap();
    fs::write(transcript.join("memory/fact.md"), "remembered").unwrap();
    fs::create_dir_all(claude.join("plugins")).unwrap();
    fs::write(claude.join("plugins/cache.bin"), "regenerable").unwrap();
    fs::write(
        claude.join("settings.json"),
        r#"{"from": "the old bottle"}"#,
    )
    .unwrap();
}

#[test]
fn a_pause_and_resume_keep_everything_but_processes() {
    let f = started();
    make_a_mess(&f);
    let head = ws(&f, &["rev-parse", "HEAD"]);
    f.ok(&["pause", "fix-it"]);
    assert!(f.machine("fix-it").is_null());
    assert_eq!(state(&f), "paused");

    f.ok(&["claude", "fix-it"]);
    assert_eq!(state(&f), "running");
    assert_eq!(
        ws(&f, &["symbolic-ref", "--short", "HEAD"]),
        "genie/fix-it-1"
    );
    assert_eq!(ws(&f, &["rev-parse", "HEAD"]), head);
    assert_eq!(ws(&f, &["stash", "list"]).lines().count(), 1);
    assert_eq!(ws(&f, &["show", ":tracked.txt"]), "staged");
    let workspace = f.workspace("fix-it");
    assert_eq!(
        fs::read_to_string(workspace.join("tracked.txt")).unwrap(),
        "unstaged\n"
    );
    // Unstripped: its first column counts.
    let status = Command::new("git")
        .arg("-C")
        .arg(&workspace)
        .args(["status", "--porcelain"])
        .envs(f.env.iter().cloned())
        .output()
        .unwrap();
    let status = String::from_utf8(status.stdout).unwrap();
    assert_eq!(
        status.lines().collect::<Vec<_>>(),
        [" D gone.txt", "MM tracked.txt", "?? untracked.txt"]
    );
    // Ignored: rebuilt, not carried.
    assert!(!workspace.join("build").exists());
    let claude = claude(&f);
    assert_eq!(
        fs::read_to_string(claude.join("projects/-workspace/session.jsonl")).unwrap(),
        "{\"the\": \"conversation\"}\n"
    );
    assert_eq!(
        fs::read_to_string(claude.join("projects/-workspace/memory/fact.md")).unwrap(),
        "remembered"
    );
    assert!(!claude.join("plugins").exists());
    // /model and all.
    assert_eq!(
        fs::read_to_string(claude.join("settings.json")).unwrap(),
        r#"{"from": "the old bottle"}"#
    );
    let ran = f.ran("fix-it");
    let last = ran.last().unwrap();
    assert_eq!(
        last[last.len() - 4..last.len() - 2],
        argv(&["attach", "claude"])
    );
}

/// The snapshot replaces all of a checkout, so a resume makes none for it to replace.
#[test]
fn a_resume_checks_out_only_what_its_snapshot_lacks() {
    let f = started();
    let scripts = |f: &Bottle| -> String {
        f.ran("fix-it")
            .iter()
            .map(|argv| argv.join(" "))
            .filter(|s| s.contains("safe.directory"))
            .collect()
    };
    for path in ["/workspace/project", "/notes"] {
        assert!(scripts(&f).contains(&format!(
            "git -C {path} -c checkout.workers=0 reset -q --hard"
        )));
    }
    f.ok(&["pause", "fix-it"]);
    f.set_cli(&{
        let mut cli = f.cli();
        cli["execs"] = json!([]);
        cli
    });
    fs::remove_file(slot(&f).join(NOTES_ARCHIVE)).unwrap();
    f.ok(&["claude", "fix-it"]);
    let made = scripts(&f);
    assert!(made.contains("safe.directory /workspace/project"), "{made}");
    assert!(!made.contains("git -C /workspace/project"), "{made}");
    assert!(
        made.contains("git -C /notes -c checkout.workers=0 reset -q --hard"),
        "{made}"
    );
    assert_eq!(status(&f, &f.workspace("fix-it")), Vec::<String>::new());
}

/// A merge under way has files git can't give back from the index.
#[test]
fn a_merge_under_way_comes_back_as_it_was() {
    let f = started();
    let there = f.workspace("fix-it");
    fs::write(there.join("other.txt"), "other\n").unwrap();
    git_in(&there, &["add", "other.txt"]);
    let commit = |text: &str| {
        fs::write(there.join("both.txt"), text).unwrap();
        git_in(&there, &["add", "both.txt"]);
        let as_someone = ["-c", "user.name=t", "-c", "user.email=t@t"];
        git_in(
            &there,
            &[&as_someone[..], &["commit", "-qm", text.trim()]].concat(),
        );
    };
    commit("base\n");
    git_in(&there, &["checkout", "-q", "-b", "theirs"]);
    commit("theirs\n");
    git_in(&there, &["checkout", "-q", "-"]);
    commit("ours\n");
    let merge = Command::new("git")
        .arg("-C")
        .arg(&there)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(["merge", "-q", "theirs"])
        .output()
        .unwrap();
    assert!(!merge.status.success());
    let (before, both) = (
        status(&f, &there),
        fs::read_to_string(there.join("both.txt")).unwrap(),
    );
    assert_eq!(before, ["UU both.txt"]);
    f.ok(&["pause", "fix-it"]);
    f.ok(&["claude", "fix-it"]);
    let there = f.workspace("fix-it");
    assert_eq!(status(&f, &there), before);
    assert_eq!(fs::read_to_string(there.join("both.txt")).unwrap(), both);
    assert_eq!(
        fs::read_to_string(there.join("other.txt")).unwrap(),
        "other\n"
    );
}

/// `git status --porcelain` in `dir`, unstripped: its first column counts.
fn status(f: &Bottle, dir: &std::path::Path) -> Vec<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["status", "--porcelain", "-uall"])
        .envs(f.env.iter().cloned())
        .output()
        .unwrap();
    assert!(out.status.success());
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect()
}

/// The names in the snapshot's workspace archive.
fn archived(f: &Bottle) -> Vec<String> {
    let out = Command::new("tar")
        .arg("-tzf")
        .arg(slot(f).join(WORKSPACE_ARCHIVE))
        .output()
        .unwrap();
    assert!(out.status.success());
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect()
}

#[test]
fn a_snapshot_carries_only_what_git_cant_give_back_worktrees_and_all() {
    let f = Bottle::new();
    fs::write(f.repo.join("clean.txt"), "as committed\n").unwrap();
    fs::write(f.repo.join(".gitignore"), "build/\n").unwrap();
    let repo = f.repo.display().to_string();
    f.git(&["-C", &repo, "add", "."]);
    f.commit(&f.repo, "files");
    f.ok(&["new", "fix-it"]);
    let workspace = f.workspace("fix-it");
    // A worktree in the checkout, and one out of it.
    let inside = workspace.join(".worktrees/inside");
    let elsewhere = f.there("fix-it").join("elsewhere");
    for (tree, branch) in [(&inside, "inside"), (&elsewhere, "elsewhere")] {
        let path = tree.display().to_string();
        ws(&f, &["worktree", "add", "-q", "-b", branch, &path]);
        fs::write(tree.join("clean.txt"), "changed\n").unwrap();
        fs::write(tree.join("new.txt"), "untracked\n").unwrap();
        fs::create_dir_all(tree.join("build")).unwrap();
        fs::write(tree.join("build/out.bin"), "ignored").unwrap();
    }
    // Another's repo in the checkout: untracked files of the checkout's, its .git and all.
    let other = workspace.join("vendor/other");
    f.git(&["init", "-q", &other.display().to_string()]);
    fs::write(other.join("theirs.txt"), "theirs\n").unwrap();
    let roots = [workspace.clone(), inside.clone(), elsewhere.clone()];
    let before: Vec<Vec<String>> = roots.iter().map(|r| status(&f, r)).collect();
    f.ok(&["pause", "fix-it"]);

    let names = archived(&f);
    let has = |n: &str| names.iter().any(|m| m == n);
    // The index has it as it is: the index gives it back.
    assert!(!has("clean.txt"), "{names:?}");
    for tree in [
        ".worktrees/inside/".to_string(),
        format!("{}/", elsewhere.display()),
    ] {
        assert!(has(&format!("{tree}.git")), "{names:?}");
        assert!(has(&format!("{tree}clean.txt")), "{names:?}");
        assert!(has(&format!("{tree}new.txt")), "{names:?}");
    }
    assert!(names.iter().all(|n| !n.contains("build/")), "{names:?}");
    assert!(has("vendor/other/theirs.txt"), "{names:?}");
    assert!(has("vendor/other/.git/HEAD"), "{names:?}");

    let _ = fs::remove_dir_all(&elsewhere);
    f.ok(&["shell", "fix-it"]);
    let after: Vec<Vec<String>> = roots.iter().map(|r| status(&f, r)).collect();
    assert_eq!(after, before);
    assert_eq!(
        fs::read_to_string(workspace.join("clean.txt")).unwrap(),
        "as committed\n"
    );
    for tree in [&inside, &elsewhere] {
        assert_eq!(
            fs::read_to_string(tree.join("clean.txt")).unwrap(),
            "changed\n"
        );
        assert!(tree.join(".gitignore").exists());
        assert!(!tree.join("build").exists());
    }
    assert!(!workspace.join(".git/bottle-deleted").exists());
    assert!(
        !workspace
            .join(".git/worktrees/inside/bottle-deleted")
            .exists()
    );
}

#[test]
fn a_snapshot_from_before_resumes_as_it_was() {
    // Every file in its archive, and no list of the deleted ones: none comes back.
    let f = started();
    make_a_mess(&f);
    let workspace = f.workspace("fix-it");
    let old = f.tmp.join("old.tar.gz");
    let made = Command::new("sh")
        .arg("-c")
        .arg(format!(
            r#"{{ printf '.git\0'; git ls-files -z -co --exclude-standard | xargs -0 sh -c 'for f do if [ -e "$f" ] || [ -L "$f" ]; then printf "%s\0" "$f"; fi; done' sh; }} | tar -czf {} --null -T -"#,
            old.display()
        ))
        .current_dir(&workspace)
        .envs(f.env.iter().cloned())
        .status()
        .unwrap();
    assert!(made.success());
    let before = status(&f, &workspace);
    f.ok(&["pause", "fix-it"]);
    let archive = slot(&f).join(WORKSPACE_ARCHIVE);
    fs::remove_file(&archive).unwrap();
    fs::copy(&old, &archive).unwrap();
    f.ok(&["shell", "fix-it"]);
    assert_eq!(status(&f, &workspace), before);
    assert!(!workspace.join("gone.txt").exists());
}

#[test]
fn the_next_snapshot_drops_what_was_kept_of_a_checkout_the_thread_no_longer_has() {
    let f = started();
    f.ok(&["pause", "fix-it"]);
    // As an older snapshot of a thread with another checkout, since taken away, would have it.
    fs::copy(
        slot(&f).join(NOTES_ARCHIVE),
        slot(&f).join("repos-gone.tar.gz"),
    )
    .unwrap();
    fs::write(slot(&f).join("work-repos-gone.txt"), "").unwrap();
    f.ok(&["shell", "fix-it"]);
    f.ok(&["pause", "fix-it"]);
    assert_eq!(names(&slot(&f)), names_of(&SNAPSHOT, "thread.json"));
}

#[test]
fn another_repo_the_thread_has_is_checked_out_snapshotted_and_given_a_lane_with_its_own() {
    let f = started();
    f.ok(&["pause", "fix-it"]);
    let tool = f.give_another_repo("fix-it");
    let repos = f.thread("fix-it")["repos"].clone();
    // A bottle made of it has it, and your repo there has a remote for the thread's lane.
    f.ok(&["shell", "fix-it"]);
    let checkout = f.there("fix-it").join("workspace/tool");
    assert_eq!(
        fs::read_to_string(checkout.join("tool.txt")).unwrap(),
        "v1\n"
    );
    let remote = |thread: &str| format!("bottle/{}/{thread}", f.key());
    assert_eq!(git_in(&tool, &["remote"]).trim(), remote("fix-it"));
    // A snapshot keeps what's only there, and a resume brings it back.
    fs::write(checkout.join("new.txt"), "never committed\n").unwrap();
    f.ok(&["pause", "fix-it"]);
    assert!(slot(&f).join("workspace-tool.tar.gz").exists());
    assert_eq!(f.thread("fix-it")["repos"], repos);
    f.ok(&["shell", "fix-it"]);
    assert_eq!(
        fs::read_to_string(checkout.join("new.txt")).unwrap(),
        "never committed\n"
    );
    // Its lane there moves with the thread's name, and goes with the thread.
    f.ok(&["pause", "fix-it"]);
    let out = format!("refs/namespaces/{}-fix-it-out/refs/heads/genie/x", f.key());
    git_in(&tool, &["update-ref", &out, "main"]);
    f.ok(&["rename", "fix-it", "fixed"]);
    assert_eq!(git_in(&tool, &["remote"]).trim(), remote("fixed"));
    let lanes = git_in(
        &tool,
        &["for-each-ref", "--format=%(refname)", "refs/namespaces/"],
    );
    assert_eq!(
        lanes.trim(),
        format!("refs/namespaces/{}-fixed-out/refs/heads/genie/x", f.key())
    );
    f.ok(&["delete", "--yes", "fixed"]);
    assert_eq!(git_in(&tool, &["remote"]).trim(), "");
    assert_eq!(
        git_in(&tool, &["for-each-ref", "refs/namespaces/"]).trim(),
        ""
    );
}

#[test]
fn a_thread_goes_on_without_another_repo_thats_gone_and_its_work_there_is_kept_till_its_back() {
    let f = started();
    f.ok(&["pause", "fix-it"]);
    let tool = f.give_another_repo("fix-it");
    f.ok(&["shell", "fix-it"]);
    let checkout = f.there("fix-it").join("workspace/tool");
    fs::write(checkout.join("new.txt"), "never committed\n").unwrap();
    f.ok(&["pause", "fix-it"]);
    let away = f.tmp.join("away");
    fs::rename(&tool, &away).unwrap();

    // A resume says so, and leaves it paused, unless it's told to go on without.
    let out = f.bottle(&["shell", "fix-it"]);
    assert_eq!(out.code, 1, "{}", out.stderr);
    assert!(
        out.stderr.contains("works in /workspace/tool too")
            && out.stderr.contains("bottle claude fix-it --force"),
        "{}",
        out.stderr
    );
    assert_eq!(state(&f), "paused");
    let out = f.bottle(&["shell", "fix-it", "--force"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(
        out.stderr.contains("/workspace/tool is left out"),
        "{}",
        out.stderr
    );
    assert!(!f.there("fix-it").join("workspace/tool").exists());
    // Attaching again needs no --force, and what only the snapshot has is still said to be lost.
    f.ok(&["shell", "fix-it"]);
    let (code, out) = f.on_terminal(
        &["delete", "fix-it"],
        &[(b"Type fix-it to delete it: ", b"no\r")],
    );
    assert_eq!(code, 1, "{out}");
    assert!(
        out.contains("whatever was never pushed in /workspace/tool, in the snapshot"),
        "{out}"
    );
    // A pause without it keeps what the one before had of it.
    f.ok(&["pause", "fix-it"]);
    assert!(slot(&f).join("workspace-tool.tar.gz").exists());
    assert!(slot(&f).join("work-workspace-tool.txt").exists());

    // Back, it's checked out again as it was left.
    fs::rename(&away, &tool).unwrap();
    f.ok(&["shell", "fix-it"]);
    let checkout = f.there("fix-it").join("workspace/tool");
    assert_eq!(
        fs::read_to_string(checkout.join("new.txt")).unwrap(),
        "never committed\n"
    );

    // Gone, it holds up none of the rest.
    f.ok(&["pause", "fix-it"]);
    fs::rename(&tool, &away).unwrap();
    let says = |args: &[&str]| {
        let said = f.ok(args);
        assert!(
            said.contains("nothing's changed in the repo of its /workspace/tool"),
            "{said}"
        );
    };
    says(&["rename", "fix-it", "fixed"]);
    f.ok(&["archive", "fixed"]);
    says(&["unarchive", "fixed"]);
    says(&["delete", "--yes", "fixed"]);
    assert!(f.threads().is_empty());
}

#[test]
fn archiving_puts_away_its_remote_in_each_repo_and_unarchiving_gives_back_your_upstreams() {
    let f = started();
    f.ok(&["pause", "fix-it"]);
    let tool = f.give_another_repo("fix-it");
    f.ok(&["shell", "fix-it"]);
    f.ok(&["pause", "fix-it"]);
    let out = format!("refs/namespaces/{}-fix-it-out/refs/heads/genie/x", f.key());
    git_in(&tool, &["update-ref", &out, "main"]);
    let remote = format!("bottle/{}/fix-it", f.key());
    git_in(&tool, &["fetch", "-q", &remote]);
    let theirs = format!("{remote}/genie/x");
    git_in(&tool, &["branch", "-q", "--track", "mine", &theirs]);
    let upstream = || {
        let format = "--format=%(upstream:short)";
        git_in(&tool, &["for-each-ref", format, "refs/heads/mine"])
            .trim()
            .to_string()
    };
    assert_eq!(upstream(), theirs);
    f.ok(&["archive", "fix-it"]);
    assert_eq!(git_in(&tool, &["remote"]).trim(), "");
    assert_eq!(upstream(), "");
    f.ok(&["unarchive", "fix-it"]);
    assert_eq!(git_in(&tool, &["remote"]).trim(), remote);
    assert_eq!(upstream(), theirs);
}

#[test]
fn deleting_a_thread_says_what_would_be_lost_in_each_repo_it_works_in() {
    let f = started();
    f.ok(&["pause", "fix-it"]);
    let tool = f.give_another_repo("fix-it");
    let loses = || {
        let (code, out) = f.on_terminal(
            &["delete", "fix-it"],
            &[(b"Type fix-it to delete it: ", b"no\r")],
        );
        assert_eq!(code, 1, "{out}");
        let lines = out.lines().skip_while(|l| !l.starts_with("Deleting"));
        lines
            .take_while(|l| !l.starts_with("Type"))
            .map(|l| l.trim().to_string())
            .collect::<Vec<_>>()
    };
    // Its snapshot is from before it had the repo, so it has nothing of it to lose.
    let nothing = ["Deleting fix-it loses nothing that isn't on your branches or origin's."];
    assert_eq!(loses(), nothing);
    f.ok(&["shell", "fix-it"]);
    assert_eq!(loses(), nothing);

    // In the other repo alone: a branch pushed to its lane there, one never pushed, and a draft.
    let checkout = f.there("fix-it").join("workspace/tool");
    git_in(&checkout, &["switch", "-q", "-c", "genie/local"]);
    f.commit(&checkout, "never pushed");
    fs::write(checkout.join("draft.txt"), "draft\n").unwrap();
    git_in(&tool, &["switch", "-q", "-c", "theirs"]);
    let pushed = f.commit(&tool, "pushed");
    git_in(&tool, &["switch", "-q", "main"]);
    git_in(&tool, &["branch", "-q", "-D", "theirs"]);
    let out = format!("refs/namespaces/{}-fix-it-out/refs/heads/genie/x", f.key());
    git_in(&tool, &["update-ref", &out, &pushed]);
    let lost = |place: &str| {
        [
            "Deleting fix-it loses:".to_string(),
            "genie/x in /workspace/tool: pushed, but not on your branches or origin's".into(),
            format!("genie/local in /workspace/tool: in {place}, never pushed"),
            format!("uncommitted changes in /workspace/tool, in {place}"),
        ]
    };
    assert_eq!(loses(), lost("the bottle"));
    f.ok(&["pause", "fix-it"]);
    assert!(slot(&f).join("work-workspace-tool.txt").exists());
    assert_eq!(loses(), lost("the snapshot"));
    // Once its lane there has the branch, it isn't lost with the bottle.
    f.ok(&["shell", "fix-it"]);
    let tip = git_in(&checkout, &["rev-parse", "HEAD"]);
    git_in(
        &tool,
        &["fetch", "-q", checkout.to_str().unwrap(), "genie/local"],
    );
    git_in(&tool, &["update-ref", &out, tip.trim()]);
    assert_eq!(
        loses()[1..],
        [lost("the bottle")[1].clone(), lost("the bottle")[3].clone()]
    );
}

/// A resume on a terminal says each step as it goes, and how long it took. Attaching replaces
/// bottle, so its timing is recorded before that.
#[test]
fn a_resume_says_what_its_doing_and_where_its_time_went() {
    let f = started();
    f.ok(&["pause", "fix-it"]);
    let (code, out) = f.on_terminal_in(
        None,
        &["claude", "fix-it"],
        &[],
        &[
            ("BOTTLE_SLOW", "0"),
            ("FAKE_CLI_SLOW", "start"),
            ("FAKE_CLI_SLOW_SECONDS", "1.5"),
        ],
    );
    assert_eq!(code, 0, "{out}");
    // While it runs, how long it's been.
    assert!(
        out.contains("\r\x1b[K  Starting its machine... 1s"),
        "{out:?}"
    );
    let screen = screen(&out);
    let steps = [
        "Checking its image",
        "Creating its machine",
        "Telling bottle serve of it",
        "Starting its machine",
        "Setting it up",
        "Making way for its repos",
        "Restoring /workspace/project",
        "Restoring Claude's conversation",
        "Starting Claude",
    ];
    let mut rows = screen.iter();
    for step in steps {
        let line = format!("  {step}... ");
        assert!(
            rows.any(|r| r.strip_prefix(&line).is_some_and(|t| t.ends_with('s'))),
            "{step}: {screen:#?}"
        );
    }
    let log = fs::read_to_string(f.home.join("logs/bottle.log")).unwrap();
    let (_, timing) = log
        .split_once("timing bottle claude fix-it, until it was attached: ")
        .unwrap_or_else(|| panic!("{log}"));
    for step in steps {
        assert!(timing.contains(&format!("s ({step})")), "{step}: {timing}");
    }
    assert!(
        timing.contains("s (in the bottle: writing the files of "),
        "{timing}"
    );
    // Off a terminal, none of it's said.
    f.ok(&["pause", "fix-it"]);
    let out = f.bottle(&["claude", "fix-it"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(
        !out.stderr.contains("Starting its machine"),
        "{}",
        out.stderr
    );
}

#[test]
fn a_resumed_thread_keeps_its_snapshot_till_the_next() {
    let f = started();
    fs::write(f.workspace("fix-it").join("first.txt"), "first\n").unwrap();
    f.ok(&["pause", "fix-it"]);
    let first = fs::read(slot(&f).join(WORKSPACE_ARCHIVE)).unwrap();
    f.ok(&["shell", "fix-it"]);
    assert_eq!(state(&f), "running");
    assert_eq!(names(&slot(&f)), names_of(&SNAPSHOT, "thread.json"));
    assert_eq!(fs::read(slot(&f).join(WORKSPACE_ARCHIVE)).unwrap(), first);
    // A record saved meanwhile carries it into its slot.
    f.ok(&["configure", "fix-it", "--memory", "4G"]);
    assert_eq!(fs::read(slot(&f).join(WORKSPACE_ARCHIVE)).unwrap(), first);
    // The next replaces it, whole.
    fs::write(f.workspace("fix-it").join("second.txt"), "second\n").unwrap();
    f.ok(&["pause", "fix-it"]);
    assert!(archived(&f).contains(&"second.txt".to_string()));
    assert!(
        names(slot(&f).parent().unwrap())
            .iter()
            .all(|n| !n.starts_with('.'))
    );
}

/// `names`, and `more`, sorted: a slot's files.
fn names_of(names: &[&str], more: &str) -> Vec<String> {
    let mut all: Vec<String> = names.iter().map(|n| n.to_string()).collect();
    all.push(more.to_string());
    all.sort();
    all
}

#[test]
fn the_sessions_are_stopped_before_the_snapshot() {
    let f = started();
    f.ok(&["claude", "fix-it"]);
    f.ok(&["pause", "fix-it"]);
    let ran = f.ran("fix-it");
    let kill = ran
        .iter()
        .position(|r| r.get(..2) == Some(&argv(&["kill", "-HUP"])[..]))
        .unwrap();
    let archive = ran
        .iter()
        .position(|r| {
            r.last()
                .is_some_and(|s| s.starts_with(&workspace_out("/workspace/project")))
        })
        .unwrap();
    assert!(kill < archive);
}

#[test]
fn a_resume_gets_the_repos_spec_as_it_is_now() {
    let f = started();
    f.ok(&["pause", "fix-it"]);
    f.ok(&["configure", "--feature", "claude"]);
    f.ok(&["claude", "fix-it"]);
    assert_eq!(
        f.record("fix-it")["spec"]["features"],
        json!(["claude", "tools"])
    );
}

#[test]
fn a_resume_gets_the_advice_as_it_is_now() {
    // Written afresh for the new bottle, not carried over from the old one.
    let mut f = started();
    f.add_runner("box");
    f.ok(&["pause", "fix-it"]);
    // What it's told of the sidecar it's given meanwhile, say.
    f.ok(&["sidecar", "configure", "fix-it", "--runner", "box"]);
    f.ok(&["claude", "fix-it"]);
    assert!(
        f.record("fix-it")["context"]
            .as_str()
            .unwrap()
            .contains("## Your sidecar")
    );
}

#[test]
fn list_shows_each_threads_snapshot_its_size_and_age() {
    let f = started();
    f.ok(&["new", "other"]);
    // Untracked: in the snapshot.
    fs::write(f.workspace("fix-it").join("big.bin"), vec![b'x'; 300_000]).unwrap();
    f.ok(&["pause", "fix-it"]);
    let size: u64 = SNAPSHOT
        .iter()
        .map(|n| fs::metadata(slot(&f).join(n)).unwrap().len())
        .sum();
    let size = format!("{:.1}K", size as f64 / 1024.0);
    let rows = f.rows();
    assert_eq!(
        rows["fix-it"][..6],
        ["paused", "local", "-", "just", "now", &size]
    );
    assert_eq!(rows["other"][..4], ["running", "local", "-", "-"]);
    // Resumed, it still has the one it came from.
    f.ok(&["shell", "fix-it"]);
    assert_eq!(
        f.rows()["fix-it"][..6],
        ["running", "local", "-", "just", "now", &size]
    );
}

#[test]
fn pausing_twice_or_with_no_bottle() {
    let f = started();
    f.ok(&["pause", "fix-it"]);
    assert!(
        f.bottle(&["pause", "fix-it"])
            .stderr
            .contains("already paused")
    );
    f.ok(&["new", "lost"]);
    let mut cli = f.cli();
    cli["machines"]
        .as_object_mut()
        .unwrap()
        .remove(&f.bottle_name("lost"));
    f.set_cli(&cli);
    let out = f.bottle(&["pause", "lost"]);
    assert!(
        out.stderr.contains("there's nothing to pause"),
        "{}",
        out.stderr
    );
}

#[test]
fn a_stopped_bottle_is_started_to_pause_it() {
    let f = started();
    f.set_machine("fix-it", json!({"state": "stopped"}));
    let before = f.calls("start").len();
    f.ok(&["pause", "fix-it"]);
    assert_eq!(
        f.calls("start")[before..],
        [argv(&["start", &f.bottle_name("fix-it")])]
    );
}

#[test]
fn a_stopped_bottle_starts_and_is_paused_with_another_repo_gone_and_its_work_there_kept() {
    let f = started();
    f.ok(&["pause", "fix-it"]);
    let tool = f.give_another_repo("fix-it");
    f.ok(&["shell", "fix-it"]);
    let new = f.there("fix-it").join("workspace/tool/new.txt");
    fs::write(&new, "never committed\n").unwrap();
    f.set_machine("fix-it", json!({"state": "stopped"}));
    let away = f.tmp.join("away");
    fs::rename(&tool, &away).unwrap();

    let said = "/workspace/tool, ";
    let out = f.bottle(&["shell", "fix-it"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(out.stderr.contains(said), "{}", out.stderr);
    f.set_machine("fix-it", json!({"state": "stopped"}));
    let out = f.bottle(&["pause", "fix-it"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(out.stderr.contains(said), "{}", out.stderr);

    fs::rename(&away, &tool).unwrap();
    let out = f.bottle(&["shell", "fix-it"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(!out.stderr.contains(said), "{}", out.stderr);
    assert_eq!(fs::read_to_string(&new).unwrap(), "never committed\n");
}

#[test]
fn a_bottle_from_before_notes_pauses_without_them_and_resumes_with_them() {
    let f = started();
    let path = f
        .thread_dir("fix-it")
        .join("bottles")
        .join(format!("{}.json", f.bottle_name("fix-it")));
    let mut record = read_json(&path).unwrap();
    record["mounts"]
        .as_array_mut()
        .unwrap()
        .retain(|m| m["path"] != "/notes");
    write_json(&path, &record);
    f.ok(&["pause", "fix-it"]);
    assert!(!slot(&f).join(NOTES_ARCHIVE).exists());
    f.ok(&["shell", "fix-it"]);
    let paths: Vec<String> = f.record("fix-it")["mounts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["path"].as_str().unwrap().to_string())
        .collect();
    assert!(paths.contains(&"/notes".to_string()), "{paths:?}");
}

// --- asking the agent first -----------------------------------------------------------

/// The events sent to the thread's agent: each one's argv and text.
fn events(f: &Bottle) -> Vec<(Vec<String>, String)> {
    f.execs("fix-it")
        .iter()
        .filter(|e| e["argv"][0] == "/usr/local/bin/bottle-event")
        .map(|e| {
            let argv = e["argv"]
                .as_array()
                .unwrap()
                .iter()
                .map(|a| a.as_str().unwrap().to_string())
                .collect();
            (argv, e["stdin"].as_str().unwrap().to_string())
        })
        .collect()
}

#[test]
fn a_pause_asks_the_agent_to_get_ready_and_waits_for_it() {
    let f = started();
    f.ok(&["claude", "fix-it"]);
    let out = f.with(
        &["pause", "fix-it"],
        &[("FAKE_CLI_EVENT", "a minute, pushing|snapshot")],
    );
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(
        out.stderr
            .contains("fix-it's agent says: a minute, pushing"),
        "{}",
        out.stderr
    );
    assert!(
        out.stderr.contains("fix-it's agent is ready"),
        "{}",
        out.stderr
    );
    assert_eq!(state(&f), "paused");
    let sent = events(&f);
    assert_eq!(sent.len(), 1);
    let (asked, text) = &sent[0];
    assert_eq!(asked[1..5], argv(&["send", "-t", "10", "-f"]));
    // An address of the snapshot ask's, for this bottle to answer.
    assert!(asked[5].starts_with("snapshot~"), "{asked:?}");
    assert!(text.starts_with("Snapshot interrupt: the user is pausing this thread."));
    assert!(text.contains("This thread has no snapshot yet."), "{text}");
    // Asked while its sessions ran, and only then were they stopped.
    let ran = f.ran("fix-it");
    let event = ran
        .iter()
        .position(|r| r[0] == "/usr/local/bin/bottle-event")
        .unwrap();
    let kill = ran
        .iter()
        .position(|r| r.get(..2) == Some(&argv(&["kill", "-HUP"])[..]))
        .unwrap();
    assert!(event < kill);

    // Resumed and paused again: told how big the last one was.
    f.ok(&["shell", "fix-it"]);
    f.ok(&["pause", "fix-it"]);
    let sent = events(&f);
    assert!(
        sent.last()
            .unwrap()
            .1
            .contains("The last snapshot of this thread took ")
    );
}

#[test]
fn with_no_session_to_ask_or_forced_it_snapshots_as_it_is() {
    let f = started();
    // The stand-in's machine has no session to take it.
    let out = f.with(&["pause", "fix-it"], &[]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(
        out.stderr.contains(
            "fix-it's agent wasn't asked to get ready (no Claude session took the message)"
        ),
        "{}",
        out.stderr
    );
    assert_eq!(state(&f), "paused");
    f.ok(&["shell", "fix-it"]);
    let before = events(&f).len();
    f.ok(&["pause", "fix-it", "--force"]);
    assert_eq!(events(&f).len(), before);
    assert_eq!(state(&f), "paused");
}

#[test]
fn ctrl_c_while_waiting_leaves_it_running() {
    let f = started();
    let mut command = Command::new(harness::BOTTLE);
    command
        .args(["pause", "fix-it"])
        .current_dir(&f.repo)
        .envs(f.env.iter().cloned())
        // Taken, and never answered.
        .env("FAKE_CLI_EVENT", "taken")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .process_group(0);
    let mut bottle = command.spawn().unwrap();
    let mut stderr = bottle.stderr.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        stderr.read_to_string(&mut text).unwrap();
        text
    });
    let deadline = Instant::now() + Duration::from_secs(30);
    while events(&f).is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(500));
    harness::signal_group(bottle.id(), rustix::process::Signal::INT);
    let status = bottle.wait().unwrap();
    let err = reader.join().unwrap();
    assert_eq!(status.code(), Some(130), "{err}");
    assert!(err.contains("waiting for it to reply"), "{err}");
    assert_eq!(state(&f), "running");
}

// --- idle snapshots: bottle serve's, of an agent at rest -------------------------------------

/// A thread whose bottle serve takes an agent quiet for 2s as at rest, its bottle's first core busy
/// as `cpu` says (the stand-in's $FAKE_CLI_CPU).
fn idling(cpu: &str) -> Bottle {
    idling_for(cpu, 2)
}

/// idling, an agent quiet for `seconds` taken as at rest.
fn idling_for(cpu: &str, seconds: u64) -> Bottle {
    let mut f = Bottle::new();
    f.set("BOTTLE_IDLE_SECONDS", seconds.to_string());
    f.set("FAKE_CLI_CPU", cpu);
    f.set("FAKE_CLI_EVENT", "snapshot");
    f.ok(&["new", "fix-it"]);
    f
}

/// Its agent at work, now, as its hooks say.
fn at_work(f: &Bottle) {
    let dir = f.home.join("activity");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(f.bottle_name("fix-it")), "").unwrap();
}

/// When its snapshot was taken, if it has one.
fn taken(f: &Bottle) -> Option<std::time::SystemTime> {
    fs::metadata(slot(f).join(CLAUDE_ARCHIVE))
        .and_then(|m| m.modified())
        .ok()
}

/// How many times its bottle's /proc/stat was read.
fn stat_reads(f: &Bottle) -> usize {
    f.execs("fix-it")
        .iter()
        .filter(|e| e["argv"] == serde_json::json!(["cat", "/proc/stat"]))
        .count()
}

fn within(seconds: u64, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    while Instant::now() < deadline {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

#[test]
fn a_new_thread_isnt_at_rest_for_an_older_ones_events() {
    let mut f = Bottle::new();
    f.set("BOTTLE_IDLE_SECONDS", "2");
    f.set("FAKE_CLI_CPU", "0");
    // An older thread of the name, its bottle's name, last at work a while ago.
    at_work(&f);
    std::thread::sleep(Duration::from_secs(3));
    f.ok(&["new", "fix-it"]);
    std::thread::sleep(Duration::from_secs(4));
    assert_eq!(taken(&f), None);
}

#[test]
fn an_agent_at_rest_is_snapshotted_without_asking_and_again_only_after_more_work() {
    let f = idling("0");
    // Never said it was at work: never snapshotted.
    std::thread::sleep(Duration::from_secs(4));
    assert_eq!(taken(&f), None);

    at_work(&f);
    assert!(within(30, || taken(&f).is_some()), "no snapshot");
    assert_eq!(state(&f), "running");
    assert!(events(&f).is_empty(), "{:?}", events(&f));
    // Three samples at rest, so four reads, settle it.
    assert_eq!(stat_reads(&f), 4);
    // Nothing done since: no other.
    let first = taken(&f).unwrap();
    std::thread::sleep(Duration::from_secs(6));
    assert_eq!(taken(&f), Some(first));
    // Nor once bottle serve's started again: that's told from what's on disk.
    f.ok(&["serve", "stop"]);
    harness::eventually("bottle serve gone", || !f.home.join("serve.sock").exists());
    f.ok(&["serve", "start"]);
    std::thread::sleep(Duration::from_secs(4));
    assert_eq!(taken(&f), Some(first));
    // More work, and at rest again: another.
    at_work(&f);
    assert!(within(30, || taken(&f) > Some(first)), "no second snapshot");
    assert!(events(&f).is_empty());
}

#[test]
fn a_busy_bottle_puts_it_off_till_its_while_is_up() {
    // A core over half busy in every sample is busy. It's looked at again IDLE later, until 8 IDLEs
    // (16s) after the first, when it's taken without looking.
    let f = idling("90");
    at_work(&f);
    let started = Instant::now();
    assert!(within(60, || taken(&f).is_some()), "no snapshot");
    assert!(
        started.elapsed() >= Duration::from_secs(16),
        "{:?}",
        started.elapsed()
    );
    let reads = stat_reads(&f);
    // The first sample settles each look, so two reads each.
    assert!(reads >= 4 && reads % 2 == 0, "{reads}");
    assert!(events(&f).is_empty());
}

#[test]
fn a_lone_hit_among_misses_is_busy() {
    // At rest, busy, then at rest from then on. The hit puts it off, and the next look finds three
    // misses.
    let f = idling("10,90,10");
    at_work(&f);
    assert!(within(30, || taken(&f).is_some()), "no snapshot");
    assert_eq!(stat_reads(&f), 3 + 4);
}

#[test]
fn work_after_it_was_put_off_starts_its_while_afresh() {
    let f = idling("90");
    at_work(&f);
    // Put off once (two reads), then at work again.
    assert!(within(30, || stat_reads(&f) >= 2), "never looked");
    std::thread::sleep(Duration::from_secs(13));
    at_work(&f);
    // 8 IDLEs from the first put-off would be up 16s after it, but the work starts them afresh.
    std::thread::sleep(Duration::from_secs(8));
    assert_eq!(taken(&f), None);
}

#[test]
fn a_pause_doesnt_ask_an_agent_quiet_since_its_last_snapshot() {
    let f = idling("0");
    at_work(&f);
    assert!(within(30, || taken(&f).is_some()), "no snapshot");
    std::thread::sleep(Duration::from_secs(3));
    let out = f.bottle(&["pause", "fix-it"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(!out.stderr.contains("agent"), "{}", out.stderr);
    assert!(events(&f).is_empty());
    assert_eq!(state(&f), "paused");
}

#[test]
fn a_pause_asks_one_at_work_since_or_still_at_it() {
    // An IDLE longer than a pause takes, so bottle serve's own snapshot of an agent at rest never
    // comes first.
    let f = idling_for("0", 6);
    at_work(&f);
    assert!(within(30, || taken(&f).is_some()), "no snapshot");
    // At work since.
    std::thread::sleep(Duration::from_millis(1100));
    at_work(&f);
    f.ok(&["pause", "fix-it"]);
    assert_eq!(events(&f).len(), 1);
    assert!(
        events(&f)[0]
            .1
            .starts_with("Snapshot interrupt: the user is pausing this thread."),
        "{}",
        events(&f)[0].1
    );
}

// --- failures ------------------------------------------------------------------------

#[test]
fn a_snapshot_that_doesnt_read_back_whole_deletes_nothing() {
    let f = started();
    let out = f.with(
        &["pause", "fix-it"],
        &[("FAKE_CLI_GARBLE", "cd \"$HOME/.claude\" && tar -czf")],
    );
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains("claude.tar.gz came back incomplete"),
        "{}",
        out.stderr
    );
    assert!(!f.machine("fix-it").is_null());
    assert_eq!(names(&slot(&f)), ["thread.json"]);
    assert_eq!(state(&f), "running");
    assert!(
        names(slot(&f).parent().unwrap())
            .iter()
            .all(|n| !n.starts_with(".staging"))
    );
}

#[test]
fn claudes_archive_is_tried_again_while_tar_sees_it_change() {
    let f = started();
    let out = f.with(
        &["pause", "fix-it"],
        &[
            ("FAKE_CLI_CHANGED", "cd \"$HOME/.claude\" && tar -czf"),
            ("FAKE_CLI_CHANGED_TIMES", "2"),
        ],
    );
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(fs::metadata(slot(&f).join(CLAUDE_ARCHIVE)).is_ok());
}

#[test]
fn claudes_archive_gives_up_saying_what_tar_said() {
    let f = started();
    let out = f.with(
        &["pause", "fix-it"],
        &[
            ("FAKE_CLI_CHANGED", "cd \"$HOME/.claude\" && tar -czf"),
            ("FAKE_CLI_CHANGED_TIMES", "4"),
        ],
    );
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains(&format!(
            "`sh` in {} failed (exit 1): tar: ./projects/x.jsonl: file changed as we read it",
            f.bottle_name("fix-it")
        )),
        "{}",
        out.stderr
    );
    assert_eq!(state(&f), "running");
}

#[test]
fn a_resume_that_fails_leaves_it_paused() {
    let f = started();
    f.ok(&["pause", "fix-it"]);
    let out = f.with(
        &["claude", "fix-it"],
        &[(
            "FAKE_CLI_FAIL_EXEC",
            "find . -mindepth 1 -maxdepth 1 -exec rm -rf",
        )],
    );
    assert_eq!(out.code, 1);
    assert!(out.stderr.contains("failed"), "{}", out.stderr);
    assert!(f.machine("fix-it").is_null());
    assert_eq!(state(&f), "paused");
    // And it resumes once whatever it was is fixed.
    f.ok(&["claude", "fix-it"]);
    assert_eq!(state(&f), "running");
}

// --- deleting a paused thread ---------------------------------------------------------

#[test]
fn deleting_a_paused_thread_never_runs_git_on_the_snapshot() {
    // A snapshot's .git is the agent's, and its config can make git run commands (core.fsmonitor
    // runs on any git status): reading it here would run them outside the sandbox.
    let f = started();
    let marker = f.tmp.join("agent-ran-this");
    ws(
        &f,
        &[
            "config",
            "core.fsmonitor",
            &format!("touch {}; false", marker.display()),
        ],
    );
    f.ok(&["pause", "fix-it"]);
    // The stand-in's machine runs on this machine; in a real one this was in the VM.
    let _ = fs::remove_file(&marker);
    f.on_terminal(
        &["delete", "fix-it"],
        &[(b"Type fix-it to delete it: ", b"no\r")],
    );
    assert!(!marker.exists());
}

#[test]
fn deleting_a_paused_thread_reads_what_would_be_lost_from_the_snapshot() {
    let f = started();
    ws(&f, &["switch", "-q", "-c", "genie/fix-it-1"]);
    ws(&f, &["commit", "-q", "--allow-empty", "-m", "never pushed"]);
    fs::write(f.workspace("fix-it").join("draft.txt"), "draft").unwrap();
    f.ok(&["pause", "fix-it"]);
    let (code, out) = f.on_terminal(
        &["delete", "fix-it"],
        &[(b"Type fix-it to delete it: ", b"fix-it\r")],
    );
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("genie/fix-it-1: in the snapshot, never pushed"),
        "{out}"
    );
    assert!(out.contains("uncommitted changes in the snapshot"), "{out}");
    // The pause's; none for the delete.
    assert_eq!(
        f.calls("delete"),
        [argv(&["delete", &f.bottle_name("fix-it"), "-f"])]
    );
    // The notes, with nothing in them, with the rest.
    assert!(!f.thread_dir("fix-it").exists());
}

/// A snapshot runs commands in the bottle, which would start it.
#[test]
fn a_stopped_thread_isnt_snapshotted_until_its_started() {
    let f = idling("0");
    // Another's bottle, so bottle serve has one to answer and runs on.
    f.ok(&["new", "other"]);
    at_work(&f);
    f.ok(&["stop", "fix-it"]);
    std::thread::sleep(Duration::from_secs(5));
    assert_eq!(state(&f), "stopped");
    // Nor once bottle serve's started again.
    f.ok(&["serve", "stop"]);
    harness::eventually("bottle serve gone", || !f.home.join("serve.sock").exists());
    f.ok(&["serve", "start"]);
    std::thread::sleep(Duration::from_secs(5));
    assert_eq!(state(&f), "stopped");
    assert_eq!(taken(&f), None);
    f.ok(&["start", "fix-it"]);
    assert!(within(30, || taken(&f).is_some()), "no snapshot");
}

/// The stand-in's machine stopped by nothing of bottle's, as a crash leaves it: bottle serve answers it
/// still.
#[test]
fn a_crashed_bottle_isnt_started_for_an_idle_snapshot() {
    let f = idling("0");
    f.set_machine("fix-it", json!({"state": "stopped", "sessions": {}}));
    at_work(&f);
    std::thread::sleep(Duration::from_secs(6));
    assert_eq!(state(&f), "stopped");
    assert_eq!(taken(&f), None);
}

/// What the agent does to get ready for a pause isn't its last work.
#[test]
fn a_paused_threads_agent_last_worked_before_it_was_asked() {
    let f = started();
    at_work(&f);
    let file = f.home.join("activity").join(f.bottle_name("fix-it"));
    let worked = std::time::UNIX_EPOCH + Duration::from_secs(1_798_651_200);
    fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(worked)
        .unwrap();
    std::thread::scope(|scope| {
        let pausing = scope.spawn(|| {
            f.with(
                &["pause", "fix-it"],
                &[("FAKE_CLI_EVENT", "one|two|three|snapshot")],
            )
        });
        harness::eventually("asked", || !events(&f).is_empty());
        at_work(&f);
        assert_ne!(fs::metadata(&file).unwrap().modified().unwrap(), worked);
        let out = pausing.join().unwrap();
        assert_eq!(out.code, 0, "{}", out.stderr);
    });
    assert_eq!(state(&f), "paused");
    assert_eq!(fs::metadata(&file).unwrap().modified().unwrap(), worked);
}

/// A pause waits for the agent, and what's set meanwhile isn't put back as it was.
#[test]
fn a_setting_changed_while_the_agent_gets_ready_is_kept() {
    let f = started();
    std::thread::scope(|scope| {
        let pausing = scope.spawn(|| {
            f.with(
                &["pause", "fix-it"],
                &[("FAKE_CLI_EVENT", "one|two|three|four|five|snapshot")],
            )
        });
        harness::eventually("asked", || !events(&f).is_empty());
        f.ok(&["configure", "fix-it", "--memory", "3G"]);
        let out = pausing.join().unwrap();
        assert_eq!(out.code, 0, "{}", out.stderr);
    });
    assert_eq!(state(&f), "paused");
    assert_eq!(f.thread("fix-it")["settings"]["memory"], "3G");
}
