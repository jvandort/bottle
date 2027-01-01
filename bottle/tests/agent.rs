//! The agent of a repo and of a thread: set, run by its feature, and kept by a snapshot, with two agents
//! made up beside bottle's own, on the stand-in bottle-runner.

mod harness;

use std::fs;
use std::path::Path;
use std::process::Command;

use harness::{Bottle, current_slot};
use serde_json::json;

/// A Bottle whose features are bottle's, and agents ada and bob, of whom bob alone takes messages.
fn with_two() -> Bottle {
    let mut f = Bottle::new();
    let ours = Path::new(env!("CARGO_MANIFEST_DIR")).join("features");
    let features = f.tmp.join("features");
    fs::create_dir(&features).unwrap();
    for entry in fs::read_dir(ours).unwrap() {
        let entry = entry.unwrap();
        std::os::unix::fs::symlink(entry.path(), features.join(entry.file_name())).unwrap();
    }
    for (id, name) in [("ada", "Ada"), ("bob", "Bob")] {
        let dir = features.join(id);
        fs::create_dir(&dir).unwrap();
        let mut agent = json!({"name": name, "session": "run.sh",
                               "state": {"path": format!(".{id}"), "exclude": ["cache"]}});
        if id == "bob" {
            agent["message"] = json!("tell.sh");
            fs::write(dir.join("tell.sh"), "exec tell-bob \"$@\"\n").unwrap();
        }
        let definition = json!({"id": id, "version": "1.0.0", "name": name,
                                "customizations": {"bottle": {"agent": agent}}});
        fs::write(
            dir.join("devcontainer-feature.json"),
            definition.to_string(),
        )
        .unwrap();
        fs::write(dir.join("install.sh"), "true\n").unwrap();
        fs::write(dir.join("run.sh"), format!("exec {id} \"$@\"\n")).unwrap();
    }
    f.set("BOTTLE_FEATURES", features.display().to_string());
    f
}

fn refused(f: &Bottle, args: &[&str]) -> String {
    let out = f.bottle(args);
    assert_eq!(out.code, 1, "{args:?}: {}{}", out.stdout, out.stderr);
    out.stderr
}

#[test]
fn with_none_set_its_refused_before_anything_is_made_or_started() {
    let f = Bottle::new();
    let says = "has no agent. Give it one there with `bottle configure --feature AGENT`. The agents are: claude";
    // Not asked whether to start one, nor for a new one's name.
    let (code, out) = f.on_terminal(&["agent", "fix-it"], &[]);
    assert_eq!(code, 1, "{out}");
    assert!(out.replace("\r\n", "").contains("has no agent."), "{out}");
    let (code, out) = f.on_terminal(&["agent"], &[(b"+ new thread", b"\r")]);
    assert_eq!(code, 1, "{out}");
    assert!(!out.contains("new thread's name"), "{out}");
    assert!(f.threads().is_empty());

    // A paused thread stays so, and a shell needs none.
    f.ok(&["new", "fix-it"]);
    f.ok(&["pause", "fix-it"]);
    let said = refused(&f, &["agent", "fix-it"]);
    assert!(said.contains(says), "{said}");
    assert!(f.machine("fix-it").is_null());
    f.ok(&["shell", "fix-it"]);

    // One it's given now comes with its next bottle, and this one is left as it is.
    let out = f.bottle(&["configure", "fix-it", "--feature", "claude"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    let said = out.stdout + &out.stderr;
    assert!(
        said.contains("features [tools, claude (overridden)]"),
        "{said}"
    );
    assert!(
        said.contains("comes with the thread's next bottle"),
        "{said}"
    );
    let said = refused(&f, &["agent", "fix-it"]);
    assert!(
        said.contains("made without the claude feature")
            && said.contains("`bottle pause fix-it`, then `bottle agent fix-it`"),
        "{said}"
    );
    f.ok(&["pause", "fix-it"]);
    f.ok(&["agent", "fix-it"]);
    assert!(!f.machine("fix-it")["sessions"]["claude"].is_null());
}

#[test]
fn a_second_agent_is_refused_and_none_of_two_is_run() {
    let f = with_two();
    // Every agent there is is suggested.
    let said = refused(&f, &["agent", "t"]);
    assert!(said.contains("The agents are: ada, bob, claude"), "{said}");
    let two = "a bottle has one agent at most, and its features have 2: ada, bob";
    let said = refused(&f, &["configure", "--feature", "ada", "--feature", "bob"]);
    assert!(said.contains(two), "{said}");
    f.ok(&["configure", "--feature", "ada"]);
    let said = refused(&f, &["configure", "--feature", "bob"]);
    assert!(said.contains(two), "{said}");
    f.ok(&["new", "t"]);
    let said = refused(&f, &["configure", "t", "--feature", "bob"]);
    assert!(said.contains(two), "{said}");
    // One in place of the other.
    f.ok(&["configure", "--no-feature", "ada", "--feature", "bob"]);
    // A spec that has two all the same.
    f.save_spec(&json!({"features": ["ada", "bob", "tools"], "memory": "2G"}));
    let said = refused(&f, &["agent", "t"]);
    assert!(said.contains(two), "{said}");
    assert!(f.machine("t")["sessions"].as_object().unwrap().is_empty());
}

#[test]
fn one_that_cant_be_sent_messages_isnt_asked_before_a_pause_nor_told_it_is() {
    let f = with_two();
    f.ok(&["configure", "--feature", "ada"]);
    f.ok(&["new", "t"]);
    let told = f.record("t")["context"].as_str().unwrap().to_string();
    assert!(told.contains("You aren't asked before a pause"), "{told}");
    assert!(!told.contains("Snapshot\ninterrupt"), "{told}");
    let out = f.bottle(&["pause", "t"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(
        out.stderr
            .contains("wasn't asked to get ready (Ada can't be sent messages)"),
        "{}",
        out.stderr
    );
    assert!(f.execs("t").iter().all(|e| e["argv"][3] != "message"));

    // Bob can be, by the script of its feature.
    f.ok(&["configure", "--no-feature", "ada", "--feature", "bob"]);
    f.ok(&["shell", "t"]);
    let told = f.record("t")["context"].as_str().unwrap().to_string();
    assert!(told.contains("Before a pause, bottle asks you"), "{told}");
    f.ok(&["pause", "t"]);
    let execs = f.execs("t");
    let sent = execs.iter().find(|e| e["argv"][3] == "message").unwrap();
    assert_eq!(sent["argv"][2], "exec tell-bob \"$@\"\n");
}

#[test]
fn each_is_run_by_its_feature_a_threads_own_too() {
    let f = with_two();
    f.ok(&["new", "one"]);
    f.ok(&["pause", "one"]);
    f.ok(&["configure", "one", "--feature", "ada"]);
    f.ok(&["agent", "one"]);
    let script = f.machine("one")["sessions"]["ada"].to_string();
    assert!(script.contains("exec ada"), "{script}");
    let ran = f.ran("one").pop().unwrap().join(" ");
    assert!(
        ran.contains(
            " ada repo=/repo-notes/project/rules global=/global-notes/rules -- /workspace/project"
        ),
        "{ran}"
    );
    f.ok(&["new", "two"]);
    f.ok(&["pause", "two"]);
    let said = f.ok(&["configure", "two", "--feature", "bob"]);
    assert!(
        said.contains("features [tools, bob (overridden)]"),
        "{said}"
    );
    f.ok(&["agent", "two"]);
    let sessions = f.machine("two")["sessions"].clone();
    assert!(
        !sessions["bob"].is_null() && sessions["ada"].is_null(),
        "{sessions}"
    );
}

#[test]
fn a_snapshot_keeps_what_its_agent_says_to_and_what_the_one_before_left() {
    let f = with_two();
    f.ok(&["configure", "--feature", "ada"]);
    f.ok(&["new", "t"]);
    let talk = |id: &str| f.there("t").join(format!("home/.{id}/talk"));
    let dir = f.there("t").join("home/.ada");
    fs::create_dir_all(dir.join("cache")).unwrap();
    fs::write(dir.join("talk"), "ada").unwrap();
    fs::write(dir.join("cache/old"), "old").unwrap();
    f.ok(&["pause", "t"]);
    let has = |name: &str| {
        let slot = current_slot(&f.thread_dir("t")).unwrap();
        slot.join(name).exists()
    };
    assert!(has("ada.tar.gz") && has("taken") && !has("claude.tar.gz"));

    // Given another, its bottle hasn't ada's, which is kept for one that has ada again.
    f.ok(&["configure", "--no-feature", "ada", "--feature", "bob"]);
    f.ok(&["agent", "t"]);
    assert!(!talk("ada").exists());
    f.ok(&["pause", "t"]);
    assert!(has("ada.tar.gz") && has("bob.tar.gz"));
    f.ok(&["configure", "--no-feature", "bob", "--feature", "ada"]);
    f.ok(&["agent", "t"]);
    assert_eq!(fs::read_to_string(talk("ada")).unwrap(), "ada");
    assert!(!f.there("t").join("home/.ada/cache").exists());
}

#[test]
fn a_snapshot_from_before_they_were_marked_is_still_one() {
    let f = Bottle::with_agent();
    f.ok(&["new", "t"]);
    let talk = f.there("t").join("home/.claude/talk");
    fs::create_dir_all(talk.parent().unwrap()).unwrap();
    fs::write(&talk, "said").unwrap();
    f.ok(&["pause", "t"]);
    fs::remove_file(current_slot(&f.thread_dir("t")).unwrap().join("taken")).unwrap();
    assert!(f.ok(&[]).contains("paused"));
    f.ok(&["agent", "t"]);
    let talk = f.there("t").join("home/.claude/talk");
    assert_eq!(fs::read_to_string(talk).unwrap(), "said");
}

/// What claude's session.sh runs claude with, at `dir` with `home`, its jq and claude standing in.
fn claude_runs(tmp: &Path, home: &Path, dir: &Path) -> String {
    let bin = tmp.join("bin");
    fs::create_dir_all(&bin).unwrap();
    for (name, says) in [("jq", "jq"), ("claude", "claude")] {
        let program = bin.join(name);
        fs::write(&program, format!("#!/bin/sh\necho {says} \"$@\"\n")).unwrap();
        Command::new("chmod")
            .arg("+x")
            .arg(&program)
            .status()
            .unwrap();
    }
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/features/claude/session.sh");
    let out = Command::new("sh")
        .args([
            "-c",
            "s=$BOTTLE_SESSION; unset BOTTLE_SESSION; eval \"$s\"",
            "claude",
        ])
        .args(["repo=/r/rules", "global=/g/rules", "--", "/work", "/notes"])
        .env("BOTTLE_SESSION", fs::read_to_string(script).unwrap())
        .env("HOME", home)
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn claudes_session_links_its_rules_trusts_its_checkouts_and_carries_on() {
    let f = Bottle::new();
    let (home, dir) = (f.tmp.join("home"), f.tmp.join("a.dir"));
    fs::create_dir_all(home.join(".claude/rules")).unwrap();
    fs::create_dir(&dir).unwrap();
    // The machine these run on may have a channel of its own.
    let ran = claude_runs(&f.tmp, &home, &dir);
    assert!(
        ran.starts_with("claude") && !ran.contains("--continue"),
        "{ran}"
    );
    for (name, to) in [("repo", "/r/rules"), ("global", "/g/rules")] {
        let link = fs::read_link(home.join(".claude/rules").join(name)).unwrap();
        assert_eq!(link, Path::new(to));
    }
    let trusted = fs::read_to_string(home.join(".claude.json")).unwrap();
    assert!(trusted.ends_with("--args /work /notes\n"), "{trusted}");

    let dir = fs::canonicalize(dir).unwrap();
    let kept: String = (dir.to_str().unwrap().chars())
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let kept = home.join(".claude/projects").join(kept);
    fs::create_dir_all(&kept).unwrap();
    fs::write(kept.join("1.jsonl"), "").unwrap();
    let ran = claude_runs(&f.tmp, &home, &dir);
    assert!(ran.starts_with("claude --continue"), "{ran}");
}
