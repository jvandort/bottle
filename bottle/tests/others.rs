//! The other repos a repo's threads work in (`bottle configure --git`), on the stand-in bottle-runner,
//! whose machines' checkouts are real.

mod harness;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use harness::{Bottle, git_in};
use serde_json::{Value, json};

/// A repo called `name`, in a directory of its own under `under`.
fn repo(f: &Bottle, under: &str, name: &str) -> PathBuf {
    let dir = f.tmp.join(under).join(name);
    fs::create_dir_all(&dir).unwrap();
    git_in(&dir, &["init", "-q", "-b", "main"]);
    fs::write(dir.join("tool.txt"), "v1\n").unwrap();
    git_in(&dir, &["add", "."]);
    f.commit(&dir, "a tool");
    dir
}

fn git_arg(at: &Path) -> String {
    format!("--git={}", at.display())
}

/// Where thread `t`'s bottle has `name`.
fn checkout(f: &Bottle, t: &str, name: &str) -> PathBuf {
    f.there(t).join("workspace").join(name)
}

#[test]
fn a_repos_threads_get_its_other_repos_with_their_next_bottles_and_keep_them() {
    let f = Bottle::new();
    f.ok(&["new", "old"]);
    f.ok(&["pause", "old"]);
    let tool = repo(&f, "src", "tool");
    let said = f.ok(&["configure", &git_arg(&tool)]);
    assert!(
        said.contains(&format!("other repos: tool ({})", tool.display())),
        "{said}"
    );
    assert!(f.ok(&["configure"]).contains("other repos tool ("));
    // Its runner and its other repos are kept by each other's changes.
    f.ok(&["configure", "--runner", "local"]);
    assert!(
        f.ok(&["configure"])
            .contains("runner this machine, other repos tool (")
    );

    // A new thread has it from the start, and one there already as it resumes.
    f.ok(&["new", "fresh"]);
    f.ok(&["shell", "old"]);
    for t in ["fresh", "old"] {
        assert!(checkout(&f, t, "tool").join("tool.txt").exists(), "{t}");
        assert_eq!(
            f.thread(t)["repos"],
            json!([{"path": "/workspace/tool", "repo": tool, "notes": "/repo-notes/tool"}])
        );
        assert!(
            f.ok(&["configure", t]).contains("other repos tool ("),
            "{t}"
        );
    }
    let mut remotes: Vec<String> = git_in(&tool, &["remote"])
        .split_whitespace()
        .map(String::from)
        .collect();
    remotes.sort();
    assert_eq!(
        remotes,
        ["fresh", "old"].map(|t| format!("bottle/{}/{t}", f.key()))
    );

    // Taken away, a thread with it keeps it, and a new one hasn't got it.
    f.ok(&["configure", "--no-git", "tool"]);
    assert!(!f.ok(&["configure"]).contains("other repos"));
    f.ok(&["pause", "old"]);
    f.ok(&["shell", "old"]);
    assert!(checkout(&f, "old", "tool").exists());
    f.ok(&["new", "newer"]);
    assert!(!checkout(&f, "newer", "tool").exists());
}

#[test]
fn claude_trusts_every_repo_of_the_thread() {
    let f = Bottle::with_agent();
    f.ok(&["configure", &git_arg(&repo(&f, "src", "tool"))]);
    f.ok(&["new", "fix-it"]);
    f.ok(&["agent", "fix-it"]);
    let ran = f.ran("fix-it").pop().unwrap();
    let (_, rest) = ran[ran.len() - 3].split_once(" -- ").unwrap();
    let mut trusted: Vec<&str> = rest.split(' ').collect();
    trusted.sort();
    assert_eq!(
        trusted,
        [
            "/global-notes",
            "/notes",
            "/repo-notes/project",
            "/repo-notes/tool",
            "/workspace/project",
            "/workspace/tool"
        ]
    );
}

#[test]
fn a_thread_can_be_given_another_repo_of_its_own_and_keeps_it() {
    let f = Bottle::new();
    let (tool, lib) = (repo(&f, "src", "tool"), repo(&f, "src", "lib"));
    for t in ["fix-it", "other"] {
        f.ok(&["new", t]);
    }
    // Paused, it's to come.
    f.ok(&["pause", "fix-it"]);
    let said = f.ok(&["configure", "fix-it", &git_arg(&tool), "--memory", "3G"]);
    let coming = format!("other repos tool ({}, still to come)", tool.display());
    assert!(
        said.contains(&coming) && said.contains("memory 3G (overridden)"),
        "{said}"
    );
    assert!(f.ok(&["configure", "fix-it"]).contains(&coming));
    assert!(f.thread("fix-it").get("repos").is_none());
    f.ok(&["configure", "fix-it", &git_arg(&lib)]);
    for t in ["fix-it", "other"] {
        if t == "other" {
            f.ok(&["pause", t]);
        }
        f.ok(&["shell", t]);
    }
    let has = json!([
        {"path": "/workspace/tool", "repo": tool, "notes": "/repo-notes/tool"},
        {"path": "/workspace/lib", "repo": lib, "notes": "/repo-notes/lib"},
    ]);
    assert_eq!(f.thread("fix-it")["repos"], has);
    assert!(f.thread("fix-it").get("coming").is_none());
    assert!(checkout(&f, "fix-it", "tool").join("tool.txt").exists());
    let remote = format!("bottle/{}/fix-it", f.key());
    assert_eq!(git_in(&tool, &["remote"]).trim(), remote);
    // No other thread has it, nor the repo's settings.
    assert!(!checkout(&f, "other", "tool").exists());
    assert!(f.thread("other").get("repos").is_none());
    assert!(!f.ok(&["configure"]).contains("other repos"));

    // What's done in it is there after a pause.
    fs::write(checkout(&f, "fix-it", "tool").join("new.txt"), "draft\n").unwrap();
    f.ok(&["pause", "fix-it"]);
    f.ok(&["shell", "fix-it"]);
    assert!(checkout(&f, "fix-it", "tool").join("new.txt").exists());
    // Given again, it's there once.
    f.ok(&["configure", "fix-it", &git_arg(&tool)]);
    assert_eq!(f.thread("fix-it")["repos"], has);
    assert!(f.thread("fix-it").get("coming").is_none());
}

/// The bottle's mount at `path`.
fn mount(f: &Bottle, t: &str, path: &str) -> Value {
    let record = f.record(t);
    let mounts = record["mounts"].as_array().unwrap();
    let found = mounts.iter().find(|m| m["path"] == path);
    found.cloned().unwrap_or(Value::Null)
}

#[test]
fn a_running_thread_given_one_has_it_at_once_and_mounted_after_a_pause() {
    let f = Bottle::new();
    let tool = repo(&f, "src", "tool");
    f.ok(&["new", "fix-it"]);
    let id = f.record("fix-it")["id"].clone();
    let said = f.ok(&["configure", "fix-it", &git_arg(&tool)]);
    assert_eq!(
        said,
        "Gave thread fix-it tool, at /workspace/tool. It adds 1M to each snapshot until you pause and resume the thread\n"
    );
    assert_eq!(f.record("fix-it")["id"], id);
    assert_eq!(f.calls("create").len(), 1);
    assert!(f.calls("stop").is_empty());
    let there = checkout(&f, "fix-it", "tool");
    assert_eq!(fs::read_to_string(there.join("tool.txt")).unwrap(), "v1\n");
    // Its repo's notes too, fetched whole, and the work without old files' contents.
    assert_eq!(mount(&f, "fix-it", "/workspace/tool")["blobless"], true);
    let notes = mount(&f, "fix-it", "/repo-notes/tool");
    assert!(notes.is_object() && notes.get("blobless").is_none());
    for path in ["/workspace/tool", "/repo-notes/tool"] {
        assert!(mount(&f, "fix-it", path).get("objects").is_none());
    }
    assert_eq!(
        f.thread("fix-it")["repos"],
        json!([{"path": "/workspace/tool", "repo": tool, "notes": "/repo-notes/tool"}])
    );
    assert!(f.thread("fix-it").get("coming").is_none());
    let remote = format!("bottle/{}/fix-it", f.key());
    assert_eq!(git_in(&tool, &["remote"]).trim(), remote);
    // ~/AGENTS.md says so, to whatever reads it next.
    let told = fs::read_to_string(f.there("fix-it").join("home/AGENTS.md")).unwrap();
    assert!(
        told.contains("/workspace/tool`") && told.contains("## Your other repos"),
        "{told}"
    );
    // Its own repo is as it was, and given again it isn't fetched again.
    let execs = |f: &Bottle| {
        let all = f.execs("fix-it");
        all.iter().filter(|e| e["step"] == "workspace").count()
    };
    let before = execs(&f);
    f.ok(&["configure", "fix-it", &git_arg(&tool)]);
    assert_eq!(execs(&f), before);

    // What's done in it is there after a pause, which has it mounted.
    fs::write(there.join("new.txt"), "draft\n").unwrap();
    f.ok(&["pause", "fix-it"]);
    f.ok(&["shell", "fix-it"]);
    assert_eq!(
        fs::read_to_string(there.join("new.txt")).unwrap(),
        "draft\n"
    );
    let mounted = mount(&f, "fix-it", "/workspace/tool");
    assert!(mounted["objects"].is_string() && mounted.get("blobless").is_none());
    let config = fs::read_to_string(there.join(".git/config")).unwrap();
    assert!(!config.contains("promisor"), "{config}");
}

#[test]
fn a_running_thread_that_cant_be_given_one_is_as_it_was_and_keeps_whats_there() {
    let f = Bottle::new();
    let tool = repo(&f, "src", "tool");
    f.ok(&["new", "fix-it"]);
    let before = f.record("fix-it");
    let as_it_was = |f: &Bottle| {
        let now = f.record("fix-it");
        assert_eq!(now["mounts"], before["mounts"]);
        assert_eq!(now["context"], before["context"]);
        assert!(f.thread("fix-it").get("repos").is_none());
        assert_eq!(
            f.thread("fix-it")["coming"],
            json!([{"name": "tool", "repo": tool}])
        );
        assert_eq!(git_in(&tool, &["remote"]).trim(), "");
    };
    let give = git_arg(&tool);
    let give = ["configure", "fix-it", &give];
    let out = f.with(&give, &[("FAKE_CLI_FAIL", "workspace")]);
    assert_ne!(out.code, 0);
    assert!(
        out.stderr.contains("thread fix-it goes on without tool")
            && out.stderr.contains("giving it again tries again"),
        "{}",
        out.stderr
    );
    as_it_was(&f);
    let there = checkout(&f, "fix-it", "tool");
    assert!(!there.exists());

    // What the agent has put there itself is neither written over nor deleted.
    fs::create_dir_all(&there).unwrap();
    fs::write(there.join("mine"), "mine\n").unwrap();
    let out = f.bottle(&give);
    assert_ne!(out.code, 0);
    assert!(
        out.stderr
            .contains("there's something in the bottle already at")
            && out.stderr.contains("/workspace/tool."),
        "{}",
        out.stderr
    );
    as_it_was(&f);
    assert_eq!(fs::read_to_string(there.join("mine")).unwrap(), "mine\n");

    // Out of the way, it's there when it's given again.
    fs::remove_dir_all(&there).unwrap();
    // With a setting changed too, both are said.
    let said = f.ok(&[&give[..], &["--memory", "3G"]].concat());
    assert!(
        said.contains("Set thread fix-it: features")
            && said.contains("\nGave thread fix-it tool, at"),
        "{said}"
    );
    assert!(there.join("tool.txt").exists());
    assert!(f.thread("fix-it").get("coming").is_none());
}

#[test]
fn a_stopped_thread_given_one_has_it_as_its_started_but_not_its_repos_settings() {
    let f = Bottle::new();
    let (tool, lib) = (repo(&f, "src", "tool"), repo(&f, "src", "lib"));
    f.ok(&["new", "fix-it"]);
    f.ok(&["stop", "fix-it"]);
    f.ok(&["configure", &git_arg(&lib)]);
    let said = f.ok(&["configure", "fix-it", &git_arg(&tool)]);
    assert!(
        said.contains("The other repo comes as the thread's started: `bottle start fix-it`"),
        "{said}"
    );
    assert_eq!(f.machine("fix-it")["state"], "stopped");
    f.ok(&["start", "fix-it"]);
    assert!(
        checkout(&f, "fix-it", "tool").join("tool.txt").exists(),
        "given to it"
    );
    assert!(!checkout(&f, "fix-it", "lib").exists(), "every thread's");
    f.ok(&["pause", "fix-it"]);
    f.ok(&["start", "fix-it"]);
    assert!(checkout(&f, "fix-it", "lib").join("tool.txt").exists());
}

#[test]
fn a_thread_isnt_given_one_it_cant_have_nor_has_one_taken() {
    let f = Bottle::new();
    f.ok(&["new", "fix-it"]);
    let (tool, lib) = (repo(&f, "src", "tool"), repo(&f, "src", "lib"));
    f.ok(&["configure", "fix-it", &git_arg(&tool)]);
    f.ok(&["configure", &git_arg(&lib)]);
    let was = f.thread("fix-it");
    let refused = |args: &[&str], why: &str| {
        let out = f.bottle(&[&["configure", "fix-it"], args].concat());
        assert_ne!(out.code, 0, "{args:?}");
        assert!(out.stderr.contains(why), "{args:?}: {}", out.stderr);
        assert_eq!(f.thread("fix-it"), was, "{args:?}");
    };
    refused(&["--no-git", "tool"], "a thread keeps every other repo");
    refused(
        &["--memory", "9G", "--no-git", "tool"],
        "a thread keeps every other repo",
    );
    refused(&[&git_arg(&f.repo)], "itself");
    refused(&["--memory", "9G", &git_arg(&f.tmp)], "is not a git repo");
    // Nor another of the name of one it has coming, its own or from the repo's settings.
    for name in ["tool", "lib"] {
        let same = repo(&f, "elsewhere", name);
        refused(&[&git_arg(&same)], "can't have two of a name");
    }
}

#[test]
fn a_threads_own_that_moved_is_found_again_once_the_threads_told_where() {
    let f = Bottle::new();
    let tool = repo(&f, "src", "tool");
    f.ok(&["new", "fix-it"]);
    f.ok(&["pause", "fix-it"]);
    f.ok(&["configure", "fix-it", &git_arg(&tool)]);
    let move_to = |from: &Path, under: &str| {
        let to = f.tmp.join(under).join("tool");
        fs::create_dir(f.tmp.join(under)).unwrap();
        fs::rename(from, &to).unwrap();
        to
    };
    // Moved before any bottle had it, it's left out, and still to come.
    let second = move_to(&tool, "second");
    let out = f.bottle(&["shell", "fix-it"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    let told = "bottle configure fix-it --git PATH";
    assert!(out.stderr.contains(told), "{}", out.stderr);
    assert!(!checkout(&f, "fix-it", "tool").exists());
    f.ok(&["pause", "fix-it"]);
    f.ok(&["configure", "fix-it", &git_arg(&second)]);
    f.ok(&["shell", "fix-it"]);
    assert!(checkout(&f, "fix-it", "tool").exists());
    // Moved since, the thread isn't gone on with until it's said where.
    f.ok(&["pause", "fix-it"]);
    let third = move_to(&second, "third");
    let out = f.bottle(&["shell", "fix-it"]);
    assert_eq!(out.code, 1, "{}", out.stderr);
    assert!(out.stderr.contains(told), "{}", out.stderr);
    f.ok(&["configure", "fix-it", &git_arg(&third)]);
    // Bottle knows it there from then on, before any bottle's made.
    let known = f.ok(&["zone", "list"]);
    assert!(known.contains(third.to_str().unwrap()), "{known}");
    f.ok(&["shell", "fix-it"]);
    assert_eq!(f.thread("fix-it")["repos"][0]["repo"], json!(third));
    assert!(!f.ok(&["configure"]).contains("other repos"));
}

#[test]
fn what_the_agent_pushes_to_another_repo_is_in_its_lane_there_for_you_to_fetch() {
    let f = Bottle::new();
    let tool = repo(&f, "src", "tool");
    f.ok(&["configure", &git_arg(&tool)]);
    f.ok(&["new", "fix-it"]);
    let there = checkout(&f, "fix-it", "tool");
    git_in(&there, &["switch", "-q", "-c", "genie/x"]);
    let commit = f.commit(&there, "for the tool");
    // As the bottle's git reaches bottle serve, as its machine. The stand-in's own remotes aren't
    // bottle serve's.
    let machines = f.cli()["machines"].as_object().unwrap().clone();
    let machine = machines.keys().next().unwrap().clone();
    let port = harness::bridge(f.home.join("services/git.sock"), machine);
    let pushed = Command::new("git")
        .args([
            "-c",
            &format!("url.http://127.0.0.1:{port}/.insteadOf=http://git.bottle.internal/"),
        ])
        .args([
            "push",
            "-q",
            "http://git.bottle.internal/workspace/tool/agent",
            "genie/x",
        ])
        .current_dir(&there)
        .envs(f.env.iter().cloned())
        .output()
        .unwrap();
    assert!(
        pushed.status.success(),
        "{}",
        String::from_utf8_lossy(&pushed.stderr)
    );
    let remote = format!("bottle/{}/fix-it", f.key());
    git_in(&tool, &["fetch", "-q", &remote]);
    let fetched = git_in(&tool, &["rev-parse", &format!("{remote}/genie/x")]);
    assert_eq!(fetched.trim(), commit.trim());
    assert_eq!(
        git_in(&f.repo, &["for-each-ref", "refs/namespaces/"]).trim(),
        ""
    );
}

#[test]
fn one_that_cant_be_another_repo_is_refused_and_nothing_is_saved() {
    let f = Bottle::new();
    f.ok(&["new", "fix-it"]);
    let tool = repo(&f, "src", "tool");
    f.ok(&["configure", &git_arg(&tool)]);
    let was = f.ok(&["configure"]);
    let refused = |args: &[&str], why: &str| {
        let out = f.bottle(args);
        assert_ne!(out.code, 0, "{args:?}");
        assert!(out.stderr.contains(why), "{args:?}: {}", out.stderr);
        assert_eq!(f.ok(&["configure"]), was, "{args:?}");
    };
    refused(&["configure", &git_arg(&f.repo)], "itself");
    // A worktree of it is the same repo.
    let tree = f.tmp.join("tree");
    git_in(&f.repo, &["worktree", "add", "-q", tree.to_str().unwrap()]);
    refused(&["configure", &git_arg(&tree)], "itself");
    let same = repo(&f, "elsewhere", "tool");
    refused(&["configure", &git_arg(&same)], "take that away first");
    refused(&["configure", &git_arg(&f.tmp)], "is not a git repo");
    let empty = f.tmp.join("empty");
    fs::create_dir(&empty).unwrap();
    git_in(&empty, &["init", "-q"]);
    refused(&["configure", &git_arg(&empty)], "has no commits");
    let borrower = f.tmp.join("borrower");
    let (from, to) = (tool.to_str().unwrap(), borrower.to_str().unwrap());
    git_in(&f.tmp, &["clone", "-q", "--shared", from, to]);
    refused(&["configure", &git_arg(&borrower)], "borrows objects");
    refused(&["configure", "--no-git", "app"], "(it has: tool)");
    // Nothing else asked for with it is saved either.
    refused(
        &["configure", "--memory", "9G", "--no-git", "app"],
        "no other repo app",
    );
    // Given again, it's there once.
    f.ok(&["configure", &git_arg(&tool)]);
    assert_eq!(f.ok(&["configure"]), was);
}

#[test]
fn one_thats_moved_is_found_again_once_its_said_where() {
    let f = Bottle::new();
    let tool = repo(&f, "src", "tool");
    f.ok(&["configure", &git_arg(&tool)]);
    f.ok(&["new", "fix-it"]);
    fs::write(checkout(&f, "fix-it", "tool").join("new.txt"), "draft\n").unwrap();
    f.ok(&["pause", "fix-it"]);
    let moved = f.tmp.join("moved/tool");
    fs::create_dir(f.tmp.join("moved")).unwrap();
    fs::rename(&tool, &moved).unwrap();
    // Until then, no thread is begun without it, nor gone on with.
    for args in [["new", "other"], ["shell", "fix-it"]] {
        let out = f.bottle(&args);
        assert_eq!(out.code, 1, "{}", out.stderr);
        assert!(
            out.stderr.contains("bottle configure --git PATH"),
            "{}",
            out.stderr
        );
    }
    assert_eq!(f.threads(), ["fix-it"]);
    // As a shell leaves a ~ in the middle of a word.
    let home = [("HOME", f.tmp.to_str().unwrap())];
    let out = f.with(&["configure", "--git=~/moved/tool"], &home);
    assert_eq!(out.code, 0, "{}", out.stderr);
    f.ok(&["shell", "fix-it"]);
    let there = checkout(&f, "fix-it", "tool");
    assert_eq!(
        fs::read_to_string(there.join("new.txt")).unwrap(),
        "draft\n"
    );
    assert_eq!(f.thread("fix-it")["repos"][0]["repo"], json!(moved));
}

#[test]
fn as_many_are_mounted_as_the_machine_has_room_for_and_the_rest_fetched() {
    let f = Bottle::new();
    for name in ["one", "two"] {
        f.ok(&["configure", &git_arg(&repo(&f, "src", name))]);
    }
    // Room for two mounts, beside its root and the four disks of its image it's on.
    let out = f.with(&["new", "fix-it"], &[("FAKE_CLI_ROOM", "7")]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    // Planned from what the runner says it has room for: asked once, never refused.
    assert_eq!(f.calls("create").len(), 1);
    let mounted = |t: &str| -> Vec<String> {
        let record = f.record(t);
        let mounts = record["mounts"].as_array().unwrap();
        let mounted = mounts.iter().filter(|m| m["objects"] != Value::Null);
        mounted
            .map(|m| m["path"].as_str().unwrap().into())
            .collect()
    };
    assert_eq!(mounted("fix-it"), ["/workspace/project", "/workspace/one"]);
    // The one fetched has all its refs are of.
    let two = |args: &[&str]| {
        let all = [
            &["exec", "fix-it", "--", "git", "-C", "/workspace/two"],
            args,
        ]
        .concat();
        f.ok(&all)
    };
    two(&["fsck"]);
    assert_eq!(
        two(&["rev-parse", "host/main"]).trim(),
        harness::git_in(&f.tmp.join("src/two"), &["rev-parse", "main"])
    );
    f.ok(&["new", "roomy"]);
    assert_eq!(
        mounted("roomy"),
        ["/workspace/project", "/workspace/one", "/workspace/two"]
    );
}

#[test]
fn a_thread_from_before_keeps_its_repo_where_it_was_and_gets_others_beside_it() {
    let f = Bottle::new();
    f.ok(&["new", "old"]);
    f.ok(&["pause", "old"]);
    // As such a thread is: its record doesn't say where its repo is, which is /workspace.
    let slot = harness::current_slot(&f.thread_dir("old")).unwrap();
    let mut record = f.thread("old");
    assert_eq!(record["workspace"], "/workspace/project");
    assert_eq!(record["repo_notes"], "/repo-notes/project");
    for path in ["workspace", "repo_notes"] {
        record.as_object_mut().unwrap().remove(path);
    }
    harness::write_json(&slot.join("thread.json"), &record);
    fs::rename(
        slot.join("workspace-project.tar.gz"),
        slot.join("workspace.tar.gz"),
    )
    .unwrap();
    fs::rename(
        slot.join("repo-notes-project.tar.gz"),
        slot.join("repo-notes.tar.gz"),
    )
    .unwrap();
    f.ok(&["shell", "old"]);
    let workspace = f.there("old").join("workspace");
    assert!(workspace.join(".git").exists());
    fs::write(workspace.join("draft.txt"), "draft\n").unwrap();
    let tool = repo(&f, "src", "tool");
    f.ok(&["configure", &git_arg(&tool)]);
    f.ok(&["pause", "old"]);
    f.ok(&["shell", "old"]);
    assert_eq!(
        fs::read_to_string(workspace.join("draft.txt")).unwrap(),
        "draft\n"
    );
    assert!(f.there("old").join("workspace2/tool/tool.txt").exists());
    let record = f.thread("old");
    assert!(record.get("workspace").is_none(), "{record}");
    assert_eq!(record["repos"][0]["path"], "/workspace2/tool");
    assert_eq!(record["repos"][0]["notes"], "/repo-notes2/tool");
    assert!(f.there("old").join("repo-notes/.git").exists());
    assert!(f.there("old").join("repo-notes2/tool/.git").exists());
    let told = f.record("old")["context"].as_str().unwrap().to_string();
    assert!(
        told.contains("After a push to `/workspace`, tell"),
        "{told}"
    );
    assert!(
        told.contains("- `/workspace2/tool`, whose shared notes are at `/repo-notes2/tool`"),
        "{told}"
    );
}

#[test]
fn a_thread_shares_the_notes_of_each_repo_it_works_in() {
    let f = Bottle::with_agent();
    let tool = repo(&f, "src", "tool");
    f.ok(&["configure", &git_arg(&tool)]);
    f.ok(&["new", "fix-it"]);
    // Made in the tool's own bottle directory, as a thread of its own would, with a lane there for
    // this one, by its repo's key.
    let store = f
        .home
        .join(harness::Repo::of(&tool).key())
        .join("repo-notes");
    let remote = |t: &str| format!("bottle/{}/{t}", f.key());
    assert_eq!(git_in(&store, &["remote"]).trim(), remote("fix-it"));
    let there = f.there("fix-it").join("repo-notes/tool");
    assert!(there.join(".git").exists());
    // What it proposes there is the tool's to review, in its view.
    git_in(&store, &["switch", "-q", "-c", "proposed"]);
    fs::write(store.join("Build.md"), "how\n").unwrap();
    git_in(&store, &["add", "."]);
    let commit = f.commit(&store, "a proposal");
    git_in(&store, &["switch", "-q", "main"]);
    git_in(&store, &["branch", "-q", "-D", "proposed"]);
    let out = format!("refs/namespaces/{}-fix-it-out/refs/heads/genie/n", f.key());
    git_in(&store, &["update-ref", &out, commit.trim()]);
    let view = f.ok_in(&tool, &[]);
    assert!(
        view.contains("project/fix-it") && view.contains("genie/n"),
        "{view}"
    );
    // A session has its rules linked to, and brought up to yours, as its own repo's are.
    f.ok(&["agent", "fix-it"]);
    let session = f.machine("fix-it")["sessions"]["claude"].to_string();
    assert!(
        session.contains("for notes in /repo-notes/project /repo-notes/tool /global-notes;"),
        "{session}"
    );
    let command = f.ran("fix-it").pop().unwrap().join(" ");
    assert!(
        command.contains(" repo-tool=/repo-notes/tool/rules "),
        "{command}"
    );
    // A snapshot keeps what isn't committed, and its lane moves with its name.
    fs::write(there.join("Draft.md"), "draft\n").unwrap();
    f.ok(&["pause", "fix-it"]);
    f.ok(&["rename", "fix-it", "fixed"]);
    assert_eq!(git_in(&store, &["remote"]).trim(), remote("fixed"));
    f.ok(&["shell", "fixed"]);
    let draft = f.there("fixed").join("repo-notes/tool/Draft.md");
    assert_eq!(fs::read_to_string(draft).unwrap(), "draft\n");
}

#[test]
fn a_threads_branches_in_another_repo_are_in_its_view_and_that_repos() {
    let f = Bottle::new();
    let tool = repo(&f, "src", "tool");
    f.ok(&["new", "plain"]);
    f.ok(&["configure", &git_arg(&tool)]);
    f.ok(&["new", "fix-it"]);
    let heading = "From other repos' threads";
    // Nothing there yet, so nothing says there could be.
    assert!(!f.ok_in(&tool, &[]).contains(heading));

    // One with something for the tool, and one that's all in its main already.
    let lane = format!("refs/namespaces/{}-fix-it-out/refs/heads/genie", f.key());
    git_in(&tool, &["update-ref", &format!("{lane}/merged"), "main"]);
    assert!(!f.ok_in(&tool, &[]).contains(heading));
    git_in(&tool, &["switch", "-q", "-c", "aside"]);
    fs::write(tool.join("new.txt"), "new\n").unwrap();
    git_in(&tool, &["add", "."]);
    let commit = f.commit(&tool, "for the tool");
    git_in(&tool, &["switch", "-q", "main"]);
    git_in(&tool, &["branch", "-q", "-D", "aside"]);
    git_in(&tool, &["update-ref", &format!("{lane}/x"), commit.trim()]);
    let own = "refs/namespaces/fix-it-out/refs/heads/genie/own";
    git_in(&f.repo, &["update-ref", own, "HEAD"]);

    let listed = f.ok_in(&tool, &[]);
    let section: Vec<&str> = listed
        .lines()
        .skip_while(|l| *l != heading)
        .skip(1)
        .take_while(|l| l.contains("genie/"))
        .collect();
    assert_eq!(section.len(), 1, "{listed}");
    assert!(
        section[0].starts_with("project/fix-it\tgenie/x\tagent\t")
            && section[0].ends_with("for the tool"),
        "{listed}"
    );
    assert!(!f.ok(&[]).contains(heading));
    // The global view says so too, by the repo.
    let elsewhere = f.tmp.join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    let global = f.ok_in(&elsewhere, &[]);
    assert!(global.contains("tool\t1 branch to review\n"), "{global}");
    // The threads' table counts what the thread holds in both.
    let git = |t: &str| {
        let listed = f.ok(&[]);
        let mut rows = listed.lines().map(|l| l.split('\t').collect::<Vec<_>>());
        let header = rows.find(|r| r[0] == "THREAD").unwrap();
        let at = header.iter().position(|h| *h == "GIT").unwrap();
        rows.find(|r| r[0] == t).unwrap()[at].to_string()
    };
    assert_eq!(git("plain"), "0B");
    assert_ne!(git("fix-it"), "0B");

    // Its thread's view, in its own repo, has each repo's under its name.
    let (code, out) = f.on_terminal_in(
        None,
        &[],
        &[
            (b"THREAD", b"/fix-it\r"),
            (b"archive", b"\r"),
            (b"genie/x", b"q"),
        ],
        &[],
    );
    assert_eq!(code, 0, "{out}");
    for said in ["genie/own", "tool", "genie/x"] {
        assert!(out.contains(said), "{said}: {out}");
    }

    // D deletes it from its lane there, once you've said y.
    let (code, out) = f.on_terminal_in(
        Some(&tool),
        &[],
        &[
            (b"From other", b"/genie/x\rD"),
            (b"lane? [y/N]", b"y\r"),
            (b"Deleted", b"q"),
        ],
        &[],
    );
    assert_eq!(code, 0, "{out}");
    let left = git_in(
        &tool,
        &["for-each-ref", "--format=%(refname)", "refs/namespaces"],
    );
    assert_eq!(left.trim(), format!("{lane}/merged"));
    assert!(!f.ok_in(&tool, &[]).contains(heading));

    // Archived, a thread isn't waiting on you.
    git_in(&tool, &["update-ref", &format!("{lane}/x"), commit.trim()]);
    assert!(f.ok_in(&tool, &[]).contains(heading));
    f.ok(&["pause", "fix-it"]);
    f.ok(&["archive", "fix-it"]);
    assert!(!f.ok_in(&tool, &[]).contains(heading));
}

/// `at`'s own feature, committed.
fn give_feature(f: &Bottle, at: &Path, definition: Value) {
    let dir = at.join(".bottle/feature");
    fs::create_dir_all(&dir).unwrap();
    let text = definition.to_string();
    fs::write(dir.join("devcontainer-feature.json"), text).unwrap();
    fs::write(dir.join("install.sh"), "#!/bin/sh\n").unwrap();
    git_in(at, &["add", "-A"]);
    f.commit(at, "its feature");
}

/// What each image built was built with, in order: its tag and its recipe.
fn builds(f: &Bottle) -> Vec<(String, Value)> {
    f.cli()["builds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| (b["tag"].as_str().unwrap().into(), b["recipe"].clone()))
        .collect()
}

#[test]
fn a_bottle_has_the_features_of_every_repo_its_thread_works_in() {
    let f = Bottle::new();
    let tool = repo(&f, "src", "tool");
    let tool_key = harness::Repo::of(&tool).key();
    let apt =
        |package: &str| json!({"customizations": {"bottle": {"apt": {"packages": [package]}}}});
    let mut needs = apt("jq");
    needs["dependsOn"] = json!({"rust": {"targets": "wasm32-unknown-unknown"}});
    give_feature(&f, &tool, needs);
    f.ok(&["configure", &git_arg(&tool)]);

    // The other's alone is the image the other's own threads have.
    f.ok(&["new", "one"]);
    let (tag, _) = builds(&f).last().unwrap().clone();
    assert!(tag.ends_with(&format!("-repo-{tool_key}")), "{tag}");
    let before = builds(&f).len();
    f.ok_in(&tool, &["new", "its-own"]);
    assert_eq!(builds(&f).len(), before);

    // With the thread's own repo's: both, each run in a directory of its own, and what both need.
    give_feature(&f, &f.repo, apt("curl"));
    f.ok(&["new", "two"]);
    let (tag, recipe) = builds(&f).last().unwrap().clone();
    let mut keys = [f.key(), tool_key];
    keys.sort();
    assert!(
        tag.ends_with(&format!("-repo-{}-repo-{}", keys[0], keys[1])),
        "{tag}"
    );
    // What they install with apt is in the stage under it.
    let made = builds(&f);
    let (under, packages) = &made[made.len() - 2];
    assert_eq!(recipe["from"], json!(under));
    let packages = packages["steps"][0]["run"][2].as_str().unwrap();
    assert!(
        packages.contains("curl") && packages.contains("jq"),
        "{packages}"
    );
    let steps = recipe["steps"].as_array().unwrap();
    let ran: Vec<&str> = steps.iter().filter_map(|s| s["cwd"].as_str()).collect();
    assert!(
        ran.ends_with(&["/run/bottle-build/repo", "/run/bottle-build/repo-2"]),
        "{ran:?}"
    );
    let has = f.record("two")["features"].to_string();
    assert!(has.contains("rust:targets=wasm32-unknown-unknown"), "{has}");
    // Kept by the cleanup after it, and used as it is.
    let before = builds(&f).len();
    f.ok(&["new", "three"]);
    assert_eq!(builds(&f).len(), before);
}

#[test]
fn another_repos_feature_that_cant_be_had_is_left_out_and_said() {
    let f = Bottle::new();
    let tool = repo(&f, "src", "tool");
    f.ok(&["configure", &git_arg(&tool)]);
    f.ok(&[
        "configure",
        "--feature",
        "rust:targets=x86_64-unknown-linux-musl",
    ]);
    for (n, (definition, why)) in [
        (
            json!({"dependsOn": {"rust": {"targets": "wasm32-unknown-unknown"}}}),
            "targets=wasm32-unknown-unknown",
        ),
        (json!({"dependsOn": {"github": {}}}), "has credentials"),
        (json!({"options": {}}), "unsupported: options"),
    ]
    .into_iter()
    .enumerate()
    {
        give_feature(&f, &tool, definition);
        let thread = format!("t{n}");
        let out = f.bottle(&["new", &thread]);
        assert_eq!(out.code, 0, "{}", out.stderr);
        assert!(
            out.stderr.contains("Going on without tool's own feature") && out.stderr.contains(why),
            "{}",
            out.stderr
        );
        assert!(checkout(&f, &thread, "tool").exists());
        assert!(!builds(&f).last().unwrap().0.contains("repo-"));
    }
}
