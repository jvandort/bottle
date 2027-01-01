//! Zones that aren't repos: made, found from beneath, worked in, and removed.

mod harness;

use std::fs;
use std::path::{Path, PathBuf};

use harness::{Bottle, Repo, git_in, read_json};
use serde_json::json;

/// A bottle whose directory `work` is a zone, with repo `work/app` in it.
fn work() -> (Bottle, PathBuf, PathBuf) {
    let f = Bottle::new();
    let work = f.tmp.join("work");
    fs::create_dir(&work).unwrap();
    let app = f.make_repo("work/app");
    f.ok_in(&work, &["zone", "init"]);
    f.ok_in(&work, &["configure", "--feature=claude"]);
    (f, work, app)
}

fn refused(f: &Bottle, cwd: &Path, args: &[&str]) -> String {
    let out = f.run(args, Some(cwd), "", &[]);
    assert_eq!(out.code, 1, "{args:?}: {}{}", out.stdout, out.stderr);
    out.stderr
}

/// What's kept of the zone called `name` at `path`.
fn kept(f: &Bottle, name: &str, path: &Path) -> PathBuf {
    f.home.join(Repo::at(name, path).key())
}

#[test]
fn a_zones_thread_lives_as_a_repos_does_but_with_no_repo() {
    let (f, work, app) = work();
    let beneath = work.join("some/where");
    fs::create_dir_all(&beneath).unwrap();
    let said = f.ok_in(&beneath, &["new", "broker"]);
    assert!(said.contains("Started thread broker"), "{said}");
    assert!(!said.contains("fetch bottle/"), "{said}");
    let dir = kept(&f, "work", &work);
    let key = Repo::at("work", &work).key();
    let bottles = dir.join("broker/bottles");
    let record = || read_json(&bottles.join(format!("{key}-broker.json"))).unwrap();
    let paths = |r: &serde_json::Value| -> Vec<String> {
        let all = r["mounts"].as_array().unwrap().iter();
        all.map(|m| m["path"].as_str().unwrap().into()).collect()
    };
    assert_eq!(
        paths(&record()),
        ["/notes", "/repo-notes/work", "/global-notes"]
    );
    // Where its permissions reach from, which its first mount isn't.
    assert_eq!(record()["zone"], json!(work));

    // Its agent is told as a repo's is (tests/fixtures/told.md), but of no repo of its own.
    let context = record()["context"].as_str().unwrap().to_string();
    assert!(context.contains("in the `work` zone."), "{context}");
    assert!(!context.contains("git fetch bottle/"), "{context}");

    // It's worked in, paused, resumed, archived and renamed, from anywhere.
    f.ok_in(&work, &["shell", "broker"]);
    f.ok_in(&f.tmp, &["pause", "work/broker"]);
    f.ok_in(&f.tmp, &["agent", "work/broker"]);
    f.ok_in(&work, &["pause", "broker"]);
    f.ok_in(&work, &["archive", "broker"]);
    let said = f.ok_in(&work, &["unarchive", "broker"]);
    assert!(!said.contains("fetch"), "{said}");
    f.ok_in(&work, &["rename", "broker", "desk"]);
    let view = f.ok_in(&work, &[]);
    assert!(view.contains("desk"), "{view}");

    // A repo in the zone is its own, before bottle has been used in it, and given to the thread.
    assert!(!f.ok_in(&app, &[]).contains("desk"));
    f.ok_in(
        &work,
        &["configure", "desk", "--git", app.to_str().unwrap()],
    );
    f.ok_in(&work, &["agent", "desk"]);
    let record = read_json(&dir.join(format!("desk/bottles/{key}-desk.json"))).unwrap();
    assert_eq!(paths(&record)[0], "/workspace/app");
    assert_eq!(record["zone"], json!(work));
    f.ok_in(&work, &["delete", "desk", "--yes"]);
}

#[test]
fn a_zone_goes_only_with_nothing_in_it() {
    let (f, work, app) = work();
    let dir = kept(&f, "work", &work);
    f.ok_in(&work, &["configure", "--memory", "4G"]);
    f.ok_in(&work, &["new", "one"]);
    let said = refused(&f, &work, &["zone", "rm", "work"]);
    assert!(
        said.contains("still has its threads (archived ones too): one"),
        "{said}"
    );
    f.ok_in(&work, &["pause", "one"]);
    f.ok_in(&work, &["archive", "one"]);
    let said = refused(&f, &f.tmp, &["zone", "rm", work.to_str().unwrap()]);
    assert!(said.contains(": one"), "{said}");
    f.ok_in(&work, &["delete", "one", "--yes"]);

    // The notes its threads shared, with something in them, then without.
    let notes = dir.join("repo-notes");
    fs::write(notes.join("lesson.md"), "learnt").unwrap();
    let said = refused(&f, &work, &["zone", "rm", "work"]);
    assert!(said.contains("still has its notes, in"), "{said}");
    fs::remove_file(notes.join("lesson.md")).unwrap();
    // Anything bottle doesn't know.
    fs::create_dir(dir.join("odd")).unwrap();
    assert!(refused(&f, &work, &["zone", "rm", "work"]).contains("/odd"));
    fs::remove_dir(dir.join("odd")).unwrap();

    // Not without saying which.
    assert_eq!(f.run(&["zone", "rm"], Some(&work), "", &[]).code, 2);

    // Its settings go with it, and nothing of the directory's does.
    assert!(f.ok(&["zone", "ls"]).contains(work.to_str().unwrap()));
    f.ok_in(&work, &["zone", "rm", "work"]);
    assert!(!dir.exists() && app.join(".git").exists());
    assert!(!f.ok(&["zone", "ls"]).contains(work.to_str().unwrap()));
    assert!(refused(&f, &work, &["new", "one"]).contains("`bottle zone init`"));
}

#[test]
fn a_thread_mistaken_for_a_nearer_zones_is_asked_of_by_directory() {
    let (f, work, _) = work();
    let near = work.join("near");
    fs::create_dir(&near).unwrap();
    let args = ["agent", "broker"];
    let (code, out) = f.on_terminal_in(Some(&near), &args, &[(b"[y/N] ", b"n\r")], &[]);
    assert_eq!(code, 0, "{out}");
    let asked = format!("Start a new thread broker in {}?", work.display());
    let near = format!("{} isn't a zone of its own", near.display());
    let out = out.replace("\r\n", "\n");
    assert!(out.contains(&asked) && out.contains(&near), "{out}");
    let (_, out) = f.on_terminal_in(Some(&work), &args, &[(b"[y/N] ", b"n\r")], &[]);
    assert!(!out.contains("zone of its own"), "{out}");
}

#[test]
fn a_zone_that_isnt_a_repo_has_no_branch_to_start_from() {
    let (f, work, _) = work();
    let said = refused(&f, &work, &["new", "one", "--from", "main"]);
    assert!(said.contains("isn't a repo"), "{said}");
}

/// It has no repo for its view to read.
#[test]
fn going_into_a_zone_that_isnt_a_repo_shows_it() {
    let (f, work, _) = work();
    f.ok_in(&work, &["new", "desk"]);
    let steps: &[(&[u8], &[u8])] = &[(b"Zones", b"G\r"), (b"desk", b"q")];
    let (code, out) = f.on_terminal_in(Some(&f.tmp), &[], steps, &[]);
    assert_eq!(code, 0, "{out}");
    assert!(!out.contains("for-each-ref"), "{out}");
}

/// As `zone ls` shows it, wherever it's run, and whether or not the directory is still there.
#[test]
fn a_zone_is_removed_by_its_name_key_or_whole_path_and_no_other() {
    let (f, work, app) = work();
    let other = f.make_repo("other/app");
    for repo in [&app, &other] {
        f.ok_in(repo, &["zone", "init"]);
    }
    fs::remove_dir_all(&other).unwrap();
    let key = Repo::at("app", &other).key();
    // Not the one in the directory it's run in, which has the name too.
    let said = refused(&f, &work, &["zone", "rm", "app"]);
    assert!(
        said.contains("more than one zone") && said.contains(&key),
        "{said}"
    );
    for relative in ["./app", "work/app", "."] {
        let said = refused(&f, &work, &["zone", "rm", relative]);
        assert!(
            said.contains(&format!("knows no zone named \"{relative}\"")),
            "{said}"
        );
    }
    // By their keys while they share a name, and by it once they don't.
    let listed = || -> Vec<String> {
        let out = f.ok(&["zone", "ls"]);
        let first = |l: &str| l.split_whitespace().next().unwrap().to_string();
        out.lines().skip(1).map(first).collect()
    };
    let mut keys = vec![Repo::at("app", &app).key(), key.clone(), "work".into()];
    keys.sort();
    assert_eq!(listed(), keys);
    let said = f.ok_in(&f.tmp, &["zone", "rm", &key]);
    assert_eq!(said, format!("Removed {key}\n"));
    assert_eq!(listed(), ["app", "work"]);
    f.ok_in(&f.tmp, &["zone", "rm", app.to_str().unwrap()]);
    f.ok_in(&app, &["zone", "rm", "work"]);
    assert_eq!(f.ok(&["zone", "ls"]).lines().count(), 1);
}

/// As a home directory is that `git init` was once run in by accident.
#[test]
fn a_repo_with_no_commits_is_said_to_be_one_and_nothing_is_made_of_it() {
    let f = Bottle::new();
    let me = f.tmp.join("me");
    fs::create_dir(&me).unwrap();
    git_in(&me, &["init", "-q"]);
    for args in [&["zone", "init"][..], &["new", "broker"]] {
        let said = refused(&f, &me, args);
        assert!(said.contains("is a git repo that has no commits"), "{said}");
    }
    assert!(!kept(&f, "me", &me).exists());
    fs::remove_dir_all(me.join(".git")).unwrap();
    f.ok_in(&me, &["zone", "init"]);
    f.ok_in(&me, &["new", "broker"]);
}

#[test]
fn a_zone_goes_with_what_a_failed_start_left_but_not_with_notes_in_it() {
    let (f, work, _) = work();
    // As a thread that was never made leaves: its lock and its notes, with no record.
    f.ok_in(&work, &["new", "one"]);
    let one = kept(&f, "work", &work).join("one");
    let left = f.tmp.join("left");
    fs::create_dir(&left).unwrap();
    fs::rename(one.join("notes"), left.join("notes")).unwrap();
    f.ok_in(&work, &["delete", "one", "--yes"]);
    fs::rename(&left, &one).unwrap();
    fs::write(one.join("lock"), "").unwrap();
    fs::write(one.join("notes/lesson.md"), "learnt").unwrap();
    assert!(refused(&f, &work, &["zone", "rm", "work"]).contains("/one"));
    fs::remove_file(one.join("notes/lesson.md")).unwrap();
    f.ok_in(&work, &["zone", "rm", "work"]);
    assert!(!one.exists());
}
