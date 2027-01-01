//! Threads: started, attached to, listed, deleted and configured, as a person does each, on the
//! stand-in bottle-runner.

mod harness;

use std::fs;

use harness::{Bottle, argv, attach_argv, current_slot, git_in, session, session_command};
use serde_json::{Value, json};

/// A record's mount's remotes, as specs: NAME:fetch=...[,push=...].
fn remote_specs(mount: &Value) -> Vec<String> {
    mount["remotes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            let mut spec = format!(
                "{}:fetch={}",
                r["name"].as_str().unwrap(),
                r["fetch"].as_str().unwrap()
            );
            if let Some(push) = r["push"].as_str() {
                spec += &format!(",push={push}");
            }
            spec
        })
        .collect()
}

fn started() -> Bottle {
    let f = Bottle::new();
    f.ok(&["new", "fix-it"]);
    f
}

/// The same, its repo's agent claude.
fn started_with_agent() -> Bottle {
    let f = Bottle::with_agent();
    f.ok(&["new", "fix-it"]);
    f
}

// --- new ---------------------------------------------------------------------------

#[test]
fn new_makes_the_bottle_and_lane_and_runs_nothing_in_it() {
    let f = Bottle::new();
    let out = f.ok(&["new", "fix-it"]);
    assert!(out.contains("Started thread fix-it"), "{out}");
    assert!(
        out.contains("Work in it with: bottle agent fix-it"),
        "{out}"
    );
    let record = f.record("fix-it");
    let mounts = record["mounts"].as_array().unwrap();
    let (workspace, notes) = (&mounts[0], &mounts[1]);
    assert_eq!(notes["path"], "/notes");
    assert_eq!(notes["repo"], json!(f.thread_dir("fix-it").join("notes")));
    assert_eq!(
        (&workspace["path"], &workspace["repo"]),
        (&json!("/workspace/project"), &json!(f.repo))
    );
    assert_eq!(
        remote_specs(workspace),
        [
            "origin:fetch=upstream",
            "host:fetch=heads",
            "agent:fetch=ns/fix-it-out,push=ns/fix-it-out",
            "user:fetch=ns/fix-it-in"
        ]
    );
    assert_eq!(workspace["branch"], "main");
    assert_eq!(f.machine("fix-it")["sessions"], json!({}));
    // Nothing but what makes the bottle.
    assert!(
        f.execs("fix-it")
            .iter()
            .all(|e| !e["step"].as_str().unwrap().is_empty()),
        "{:?}",
        f.ran("fix-it")
    );
    let context = record["context"].as_str().unwrap();
    for told in [
        "# Thread `fix-it`",
        "genie/fix-it",
        "git fetch bottle/fix-it && git switch genie/<feature>",
        "`git push -u agent <branch>`",
        "**Fetch `user`** before you start new changes or push existing ones",
        "This thread's first is `genie/fix-it`",
        "**Push as you go**, without being asked",
        "`bottle cp fix-it:<path> <destination>`",
    ] {
        assert!(context.contains(told), "{told} in {context}");
    }
    assert!(!context.contains("work`"));
    assert_eq!(
        git_in(&f.repo, &["config", "remote.bottle/fix-it.uploadpack"]),
        "git --namespace=fix-it-out upload-pack"
    );
}

#[test]
fn new_from_a_branch() {
    let f = Bottle::new();
    git_in(&f.repo, &["branch", "release"]);
    f.ok(&["new", "fix-it", "--from", "release"]);
    assert_eq!(f.record("fix-it")["mounts"][0]["branch"], "release");
}

#[test]
fn the_repos_spec_is_checked_and_saved_first() {
    let f = Bottle::new();
    f.ok(&["new", "fix-it"]);
    assert_eq!(
        f.repo_spec(),
        Some(json!({"features": ["tools"], "memory": "2G"}))
    );
    assert_eq!(
        f.record("fix-it")["spec"],
        json!({"features": ["tools"], "memory": "2G", "labels": {"thread": "fix-it"}})
    );
}

#[test]
fn new_refuses_a_bad_name_or_a_taken_one() {
    let f = Bottle::new();
    for name in ["Fix", "fix_it", "fix-", "fix--it"] {
        let out = f.bottle(&["new", name]);
        assert_eq!(out.code, 1, "{name}");
        assert!(
            out.stderr.contains("invalid thread name"),
            "{name}: {}",
            out.stderr
        );
    }
    f.ok(&["new", "fix-it"]);
    assert!(
        f.bottle(&["new", "fix-it"])
            .stderr
            .contains("thread fix-it already exists")
    );
}

#[test]
fn a_failed_bottle_leaves_no_thread() {
    let f = Bottle::new();
    let out = f.with(&["new", "fix-it"], &[("FAKE_CLI_FAIL", "create")]);
    assert_eq!(out.code, 1);
    assert!(out.stderr.contains("creating failed"), "{}", out.stderr);
    assert_eq!(git_in(&f.repo, &["remote"]), "");
    assert!(current_slot(&f.thread_dir("fix-it")).is_none());
}

#[test]
fn the_same_thread_name_in_two_repos_gets_two_bottles() {
    let f = Bottle::new();
    let other = f.make_repo("elsewhere/project");
    f.ok(&["new", "fix-it"]);
    f.ok_in(&other, &["new", "fix-it"]);
    assert_eq!(f.cli()["machines"].as_object().unwrap().len(), 2);
}

// --- attached to -------------------------------------------------------------------

/// Whether `ran` started a session in the background.
fn starts_a_session(ran: &[String]) -> bool {
    ran.get(4..6) == Some(&argv(&["attach", "--background"])[..])
}

#[test]
fn claude_starts_the_session_once_and_attaches() {
    let f = started_with_agent();
    f.ok(&["agent", "fix-it"]);
    assert_eq!(
        f.machine("fix-it")["sessions"],
        json!({"claude": session("claude")})
    );
    assert_eq!(f.ran("fix-it").last().unwrap(), &attach_argv("claude"));
    f.ok(&["agent", "fix-it"]);
    // Reattached, not started again.
    assert_eq!(
        f.ran("fix-it")
            .iter()
            .filter(|r| starts_a_session(r))
            .count(),
        1
    );
}

#[test]
fn the_attach_can_start_its_session_again() {
    // With the command the session was started with, for a session shpool can no longer show.
    let f = started_with_agent();
    f.ok(&["agent", "fix-it"]);
    let ran = f.ran("fix-it");
    let last = ran.last().unwrap();
    assert_eq!(last[last.len() - 3], session_command("claude"));
    let started = ran.iter().find(|r| starts_a_session(r)).unwrap();
    assert_eq!(
        &started[started.len() - 3..],
        argv(&["--cmd", &last[last.len() - 3], "claude"])
    );
}

#[test]
fn a_shell_is_a_session_of_its_own() {
    let f = started();
    f.ok(&["shell", "fix-it"]);
    assert_eq!(f.machine("fix-it")["sessions"]["shell"], "exec bash -l");
    let ran = f.ran("fix-it");
    let last = ran.last().unwrap();
    assert_eq!(last[last.len() - 4], "shell");
}

#[test]
fn a_session_whose_program_exited_is_started_again() {
    // shpool still lists it, and attaching would get a plain shell instead.
    let f = started_with_agent();
    f.set_machine(
        "fix-it",
        json!({"sessions": {"claude": session("claude")}, "exited": ["claude"]}),
    );
    f.ok(&["agent", "fix-it"]);
    assert!(
        f.ran("fix-it")
            .contains(&argv(&["shpool", "kill", "claude"]))
    );
    assert_eq!(
        f.ran("fix-it")
            .iter()
            .filter(|r| starts_a_session(r))
            .count(),
        1
    );
    assert_eq!(f.machine("fix-it")["exited"], json!([]));
}

#[test]
fn a_stopped_bottle_is_started_and_claude_started_again() {
    let f = started_with_agent();
    // The VM stopped, and its processes with it.
    f.set_machine("fix-it", json!({"state": "stopped", "sessions": {}}));
    let before = f.calls("start").len();
    f.ok(&["agent", "fix-it"]);
    assert_eq!(
        f.calls("start")[before..],
        [argv(&["start", &f.bottle_name("fix-it")])]
    );
    assert_eq!(
        f.machine("fix-it")["sessions"],
        json!({"claude": session("claude")})
    );
}

#[test]
fn a_missing_bottle_says_where_the_branches_are() {
    let f = started_with_agent();
    let mut state = f.cli();
    state["machines"]
        .as_object_mut()
        .unwrap()
        .remove(&f.bottle_name("fix-it"));
    f.set_cli(&state);
    let out = f.bottle(&["agent", "fix-it"]);
    assert_eq!(out.code, 1);
    for said in [
        "is gone, and with it everything that wasn't pushed",
        "What was pushed is in your repo: `git fetch bottle/fix-it`",
        "`bottle delete fix-it` removes what's left of the thread",
    ] {
        assert!(out.stderr.contains(said), "{said} in {}", out.stderr);
    }
}

#[test]
fn an_unknown_thread_is_started_and_attached_to_if_you_say_so() {
    let f = started_with_agent();
    for (command, session) in [("agent", "claude"), ("shell", "shell")] {
        let name = format!("new-{session}");
        let (code, out) = f.on_terminal(&[command, &name], &[(b"[y/N] ", b"y\r")]);
        assert_eq!(code, 0, "{out}");
        assert!(out.contains(&format!("has no thread {name}")), "{out}");
        assert!(out.contains("Its threads are fix-it"), "{out}");
        assert!(out.contains(&format!("Started thread {name}")), "{out}");
        assert_eq!(f.ran(&name).last().unwrap(), &attach_argv(session));
    }
    assert!(git_in(&f.repo, &["remote"]).contains("new-claude"));
}

// A name mistyped would make a thread nobody wanted.
#[test]
fn an_unknown_thread_is_started_only_if_you_say_so() {
    let f = started_with_agent();
    for answer in [&b"\r"[..], b"n\r"] {
        let (code, out) = f.on_terminal(&["agent", "fix-tt"], &[(b"[y/N] ", answer)]);
        assert_eq!(code, 0, "{out}");
        assert!(out.contains("Started nothing"), "{out}");
    }
    assert_eq!(f.cli()["machines"].as_object().unwrap().len(), 1);
    assert!(!git_in(&f.repo, &["remote"]).contains("fix-tt"));
}

#[test]
fn an_unknown_thread_off_a_terminal_is_refused() {
    let f = started_with_agent();
    let out = f.bottle(&["agent", "fix-tt"]);
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains("has no thread fix-tt") && out.stderr.contains("`bottle new fix-tt`"),
        "{}",
        out.stderr
    );
    assert_eq!(f.cli()["machines"].as_object().unwrap().len(), 1);
}

#[test]
fn an_unknown_thread_with_a_bad_name_starts_nothing() {
    let f = started_with_agent();
    let out = f.bottle(&["agent", "Nope"]);
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains("invalid thread name \"Nope\""),
        "{}",
        out.stderr
    );
    assert_eq!(f.cli()["machines"].as_object().unwrap().len(), 1);
}

#[test]
fn an_unknown_thread_elsewhere() {
    let f = started();
    let out = f.bottle(&["pause", "nope"]);
    assert!(
        out.stderr.contains("no thread named \"nope\""),
        "{}",
        out.stderr
    );
    assert!(out.stderr.contains("(threads: fix-it)"), "{}", out.stderr);
}

#[test]
fn attaching_on_a_terminal_titles_it_with_the_thread() {
    let f = started_with_agent();
    let (code, out) = f.on_terminal(&["agent", "fix-it"], &[]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("\x1b]0;fix-it\x07"), "{out:?}");
    // Not without one: there's no title to set.
    assert!(!f.ok(&["agent", "fix-it"]).contains("\x1b]0;"));
}

#[test]
fn attaching_makes_it_most_recently_active_and_leaves_its_configuration() {
    let f = started_with_agent();
    f.ok(&["new", "other"]);
    let recent = |f: &Bottle| f.threads();
    assert_eq!(recent(&f), ["other", "fix-it"]);
    let slot = current_slot(&f.thread_dir("fix-it"));
    f.ok(&["agent", "fix-it"]);
    assert_eq!(recent(&f), ["fix-it", "other"]);
    // thread.json not written.
    assert_eq!(current_slot(&f.thread_dir("fix-it")), slot);
}

#[test]
fn the_menu_without_a_terminal_lists_the_threads_for_a_program_to_read() {
    let f = started();
    git_in(
        &f.repo,
        &[
            "update-ref",
            "refs/namespaces/fix-it-out/refs/heads/genie/fix-it-1",
            "HEAD",
        ],
    );
    // `bottle` without a terminal: its tables' fields split by tabs, the threads' header first.
    let out = f.ok(&[]);
    let header = out.lines().find(|l| l.starts_with("THREAD\t")).expect(&out);
    assert_eq!(
        header.split('\t').collect::<Vec<_>>(),
        [
            "THREAD", "ACTIVE", "STATE", "SNAPSHOT", "", "GIT", "NOTES", "DISK", "RUNNER",
            "SIDECAR", "GOAL", "PATH"
        ]
    );
    // Its branches aren't listed: a thread can have a great many. Its lane holds nothing your
    // main doesn't.
    let rows = f.table("THREAD");
    assert_eq!(rows.len(), 1, "{out}");
    let row = &rows[0];
    let cells: Vec<&str> = [
        "THREAD", "ACTIVE", "STATE", "SNAPSHOT", "", "GIT", "RUNNER", "SIDECAR",
    ]
    .iter()
    .map(|h| row[*h].as_str())
    .collect();
    assert_eq!(
        cells,
        ["fix-it", "just now", "running", "-", "", "0B", "local", "-"]
    );
    assert!(row["NOTES"].ends_with('K'), "{row:?}");
    assert!(row["PATH"].ends_with("notes"), "{row:?}");
}

// --- deleted -----------------------------------------------------------------------

/// `bottle delete fix-it` on a terminal, `typed` typed when it asks for the name.
fn delete_typing(f: &Bottle, typed: &[u8]) -> (i32, String) {
    delete_typing_with(f, typed, &[])
}

fn delete_typing_with(f: &Bottle, typed: &[u8], env: &[(&str, &str)]) -> (i32, String) {
    f.on_terminal_in(
        None,
        &["delete", "fix-it"],
        &[(b"Type fix-it to delete it: ", typed)],
        env,
    )
}

#[test]
fn yes_deletes_the_bottle_lane_remote_and_record() {
    let f = started();
    git_in(
        &f.repo,
        &[
            "update-ref",
            "refs/namespaces/fix-it-out/refs/heads/genie/fix-it-1",
            "HEAD",
        ],
    );
    f.ok(&["delete", "fix-it", "--yes"]);
    assert_eq!(f.cli()["machines"], json!({}));
    assert_eq!(git_in(&f.repo, &["for-each-ref", "refs/namespaces"]), "");
    assert_eq!(git_in(&f.repo, &["remote"]), "");
    // The record and snapshot are gone, and the notes, with nothing in them, with them.
    assert!(!f.thread_dir("fix-it").exists());
}

#[test]
fn delete_without_a_terminal_needs_yes() {
    let f = started();
    let out = f.bottle(&["delete", "fix-it"]);
    assert_eq!(out.code, 1);
    assert!(out.stderr.contains("needs --yes"), "{}", out.stderr);
    assert!(f.cli()["machines"].get(f.bottle_name("fix-it")).is_some());
}

#[test]
fn delete_says_what_would_be_lost_and_asks_for_the_name() {
    let f = started();
    let head = git_in(&f.repo, &["rev-parse", "HEAD"]);
    let tree = git_in(&f.repo, &["rev-parse", "HEAD^{tree}"]);
    let pushed = f.git(&[
        "-C",
        &f.repo.display().to_string(),
        "commit-tree",
        &tree,
        "-p",
        &head,
        "-m",
        "pushed",
    ]);
    git_in(
        &f.repo,
        &[
            "update-ref",
            "refs/namespaces/fix-it-out/refs/heads/genie/fix-it-2",
            &pushed,
        ],
    );
    let workspace = f.workspace("fix-it");
    git_in(&workspace, &["switch", "-q", "-c", "genie/fix-it-3"]);
    f.commit(&workspace, "never pushed");
    fs::write(workspace.join("notes.txt"), "draft").unwrap();
    let (code, out) = delete_typing(&f, b"fix-it-not\r");
    assert_eq!(code, 1, "{out}");
    assert!(
        out.contains("genie/fix-it-2: pushed, but not on your branches or origin's"),
        "{out}"
    );
    assert!(
        out.contains("genie/fix-it-3: in the bottle, never pushed"),
        "{out}"
    );
    assert!(out.contains("uncommitted changes in the bottle"), "{out}");
    assert!(!out.contains("main:"), "{out}");
    assert!(out.contains("Not deleted."), "{out}");
    assert!(f.cli()["machines"].get(f.bottle_name("fix-it")).is_some());
    let (code, out) = delete_typing(&f, b"fix-it\r");
    assert_eq!(code, 0, "{out}");
    assert_eq!(f.cli()["machines"], json!({}));
}

#[test]
fn no_answer_deletes_nothing() {
    let f = started();
    // The end of input; Ctrl-C.
    for answer in [b"\x04", b"\x03"] {
        let (code, out) = delete_typing(&f, answer);
        assert_eq!(code, 1, "{answer:?}: {out}");
        assert!(out.contains("Not deleted."), "{out}");
        assert!(f.cli()["machines"].get(f.bottle_name("fix-it")).is_some());
    }
}

#[test]
fn nothing_to_lose() {
    let f = started();
    let (code, out) = delete_typing(&f, b"fix-it\r");
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("loses nothing"), "{out}");
}

#[test]
fn a_stopped_bottle_is_started_to_look() {
    let f = started();
    f.set_machine("fix-it", json!({"state": "stopped"}));
    let before = f.calls("start").len();
    delete_typing(&f, b"fix-it\r");
    assert_eq!(
        f.calls("start")[before..],
        [argv(&["start", &f.bottle_name("fix-it")])]
    );
}

#[test]
fn a_bottle_that_cant_be_asked_is_said_to_lose_whatever_is_in_it() {
    // One broken from inside (its /etc/passwd gone, say), so nothing runs in it.
    let f = started();
    let (code, out) =
        delete_typing_with(&f, b"fix-it\r", &[("FAKE_CLI_FAIL_EXEC", "for-each-ref")]);
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("whatever is in the bottle, which couldn't be asked what it has"),
        "{out}"
    );
    assert_eq!(f.cli()["machines"], json!({}));
}

#[test]
fn a_thread_whose_bottle_is_gone() {
    let f = started();
    let mut state = f.cli();
    state["machines"]
        .as_object_mut()
        .unwrap()
        .remove(&f.bottle_name("fix-it"));
    f.set_cli(&state);
    let before = f.calls("delete").len();
    f.ok(&["delete", "fix-it", "--yes"]);
    assert_eq!(f.calls("delete").len(), before);
    assert_eq!(git_in(&f.repo, &["remote"]), "");
}

// --- the repo's spec ---------------------------------------------------------------

#[test]
fn configure_without_options_shows_the_default_until_set() {
    let f = Bottle::new();
    assert_eq!(
        f.ok(&["configure"]),
        "features [tools], memory 2G, disks [/:64G] (the default; nothing set yet)\n"
    );
}

#[test]
fn features_added_given_options_and_taken_away_memory_and_disk_set() {
    let f = Bottle::new();
    assert_eq!(
        f.ok(&["configure", "--feature", "jvm:version=17", "--memory", "8G"]),
        "Set project's spec: features [jvm:version=17, tools], memory 8G, disks [/:64G]\n"
    );
    f.ok(&[
        "configure",
        "--feature",
        "jvm:version=21",
        "--feature",
        "claude",
    ]);
    assert_eq!(
        f.repo_spec(),
        Some(json!({"features": ["claude", "jvm:version=21", "tools"], "memory": "8G"}))
    );
    f.ok(&["configure", "--no-feature", "jvm", "--feature", "python"]);
    assert_eq!(
        f.repo_spec(),
        Some(json!({"features": ["claude", "python", "tools"], "memory": "8G"}))
    );
    assert_eq!(
        f.ok(&["configure", "--disk", "/:50G"]),
        "Set project's spec: features [claude, python, tools], memory 8G, disks [/:50G]\n"
    );
    assert_eq!(
        f.ok(&["configure"]),
        "features [claude, python, tools], memory 8G, disks [/:50G]\n"
    );
    assert_eq!(f.repo_spec().unwrap()["disks"], json!({"/": "50G"}));
    // Its root's size the default again: every bottle has one.
    assert_eq!(
        f.ok(&["configure", "--no-disk", "/"]),
        "Set project's spec: features [claude, python, tools], memory 8G, disks [/:64G]\n"
    );
    assert!(f.repo_spec().unwrap().get("disks").is_none());
    f.ok(&["configure", "--disk", "/:50G"]);
    // What --disk was, before disks were one thing.
    let out = f.bottle(&["configure", "--disk", "50G"]);
    assert_eq!(out.code, 2);
    assert!(
        out.stderr.contains("or --disk /:50G for its root"),
        "{}",
        out.stderr
    );
}

#[test]
fn a_feature_taken_away_is_named_alone_and_must_be_there() {
    let f = Bottle::new();
    for (args, error) in [
        (
            &["--no-feature", "tools:x=1"][..],
            "takes a feature's name alone, e.g. tools",
        ),
        (
            &["--no-feature", "tools", "--feature", "tools"],
            "both name tools",
        ),
        // A usage error names what's wrong, in the argument parser's own words.
        (&["--memory", "8G", "--no-memory"], "--no-memory"),
        // A thread comes first: a word after a flag that takes none isn't one.
        (
            &["--no-memory", "50G"],
            "unexpected argument '50G': the thread comes first",
        ),
        (
            &["--memory", "8G", "fix-it"],
            "unexpected argument 'fix-it'",
        ),
    ] {
        let mut all = vec!["configure"];
        all.extend(args);
        let out = f.bottle(&all);
        assert_eq!(out.code, 2, "{args:?}");
        assert!(out.stderr.contains(error), "{args:?}: {}", out.stderr);
    }
    let out = f.bottle(&["sidecar", "configure", "--memory", "8G", "fix-it"]);
    assert_eq!(out.code, 2);
    assert!(
        out.stderr
            .contains("the thread comes first, `bottle sidecar configure THREAD [OPTIONS]`"),
        "{}",
        out.stderr
    );
    let out = f.bottle(&["configure", "--no-feature", "jvm"]);
    assert_eq!(out.code, 1);
    assert!(
        out.stderr
            .contains("there's no feature jvm to take away (features: tools)"),
        "{}",
        out.stderr
    );
    assert_eq!(f.repo_spec(), None);
}

#[test]
fn a_spec_is_checked_before_its_saved() {
    let f = Bottle::new();
    f.ok(&["configure", "--memory", "2G"]);
    let out = f.bottle(&["configure", "--feature", "nope"]);
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains("no feature named \"nope\""),
        "{}",
        out.stderr
    );
    assert_eq!(
        f.repo_spec(),
        Some(json!({"features": ["tools"], "memory": "2G"}))
    );
}

#[test]
fn what_bottle_needs_cant_be_taken_away_and_a_spec_saved_without_it_has_it() {
    let f = Bottle::new();
    let out = f.bottle(&["configure", "--no-feature", "tools"]);
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains(
            "bottle's threads need the tools feature: shpool, which every thread's sessions run in"
        ),
        "{}",
        out.stderr
    );
    assert_eq!(f.repo_spec(), None);
    f.save_spec(&json!({"features": ["claude"], "memory": "4G"}));
    assert_eq!(
        f.repo_spec(),
        Some(json!({"features": ["claude", "tools"], "memory": "4G"}))
    );
    f.ok(&["new", "fix-it"]);
    assert_eq!(
        f.record("fix-it")["spec"]["features"],
        json!(["claude", "tools"])
    );
}

#[test]
fn a_new_thread_gets_the_spec_and_its_name() {
    let f = Bottle::new();
    f.ok(&["configure", "--feature", "claude"]);
    f.ok(&["new", "fix-it"]);
    assert_eq!(
        f.record("fix-it")["spec"],
        json!({"features": ["claude", "tools"], "memory": "2G", "labels": {"thread": "fix-it"}})
    );
    assert!(f.repo_spec().unwrap().get("labels").is_none());
}

#[test]
fn a_threads_context_says_what_a_pause_keeps() {
    let f = started_with_agent();
    let record = f.record("fix-it");
    let context = record["context"].as_str().unwrap();
    for told in [
        "## Snapshots and pauses",
        "bottle snapshots this thread's checkouts (`/workspace/project`, `/notes`, `/repo-notes/project`, `/global-notes`)",
        "an event from the\n`snapshot` address",
        "## Shared notes",
        "## Your notes",
        "Their `main` tracks `agent/main`. Commit to `main`",
        "could resume this thread from them alone",
    ] {
        assert!(context.contains(told), "{told}");
    }
}

#[test]
fn a_repos_spec_cant_give_labels() {
    let f = Bottle::with_agent();
    f.save_spec(&json!({"features": ["tools"], "memory": "2G", "labels": {"thread": "other"}}));
    for args in [&["new", "t"][..], &["configure", "--memory", "4G"]] {
        let out = f.bottle(args);
        assert_ne!(out.code, 0, "{args:?}");
        assert!(
            out.stderr.contains("can't give labels"),
            "{args:?}: {}",
            out.stderr
        );
    }
    assert_eq!(f.cli()["machines"], json!({}));
}

#[test]
fn permissions_are_the_repos_and_a_threads_own_from_its_next_bottle() {
    let f = started();
    let permissions = |thread: &str| f.record(thread)["spec"].get("permissions").cloned();
    // Its own, which the bottle it has doesn't get.
    let said = f.ok(&["configure", "fix-it", "--permission", "message-zone"]);
    assert!(
        said.contains("permissions [message-zone (overridden)]"),
        "{said}"
    );
    assert!(
        said.contains("It comes with the thread's next bottle"),
        "{said}"
    );
    assert_eq!(permissions("fix-it"), None);
    f.ok(&["pause", "fix-it"]);
    f.ok(&["start", "fix-it"]);
    assert_eq!(permissions("fix-it"), Some(json!(["message-zone"])));
    // The repo's, for every thread.
    let said = f.ok(&["configure", "--permission", "message-zone"]);
    assert!(said.contains("permissions [message-zone]"), "{said}");
    f.ok(&["new", "other"]);
    assert_eq!(permissions("other"), Some(json!(["message-zone"])));
    // Taken away: a thread's own only from it.
    f.ok(&["configure", "fix-it", "--no-permission", "message-zone"]);
    let out = f.bottle(&["configure", "fix-it", "--no-permission", "message-zone"]);
    assert_ne!(out.code, 0);
    assert!(
        out.stderr
            .contains("one the repo gives can't be taken away"),
        "{}",
        out.stderr
    );
    f.ok(&["configure", "--no-permission", "message-zone"]);
    f.ok(&["pause", "fix-it"]);
    f.ok(&["start", "fix-it"]);
    assert_eq!(permissions("fix-it"), None);
    // One there isn't, and a sidecar's, are refused.
    let out = f.bottle(&["configure", "--permission", "root"]);
    assert!(
        out.stderr.contains("unknown permission root"),
        "{}",
        out.stderr
    );
    let out = f.bottle(&["sidecar", "configure", "--permission", "message-zone"]);
    assert_eq!(out.code, 2, "{}", out.stderr);
}

#[test]
fn every_repo_is_listed_wherever_its_run() {
    let f = Bottle::new();
    let other = f.make_repo("other");
    f.ok(&["new", "a"]);
    f.ok_in(&other, &["configure", "--memory", "2G"]);
    let out = f.ok_in(&f.tmp, &["zone", "list"]);
    let mut rows: Vec<Vec<&str>> = out
        .lines()
        .skip(1)
        .map(|l| l.split_whitespace().skip(1).collect())
        .collect();
    rows.sort();
    let (other, repo) = (other.display().to_string(), f.repo.display().to_string());
    assert_eq!(rows, [vec![other.as_str(), "0"], vec![repo.as_str(), "1"]]);
}

// --- a thread's own settings, over the repo's ------------------------------------------

/// A thread's settings, as its record keeps them.
fn settings(f: &Bottle) -> Value {
    f.thread("fix-it")["settings"].clone()
}

#[test]
fn bottles_can_have_nested_virtualization_as_the_repo_says_or_the_thread() {
    let f = Bottle::with_agent();
    f.ok(&["new", "fix-it"]);
    f.ok(&["new", "other"]);
    let nested = |t: &str| {
        f.ok(&["pause", t]);
        f.ok(&["agent", t]);
        f.machine(t)["nested"].clone()
    };
    assert_eq!(nested("fix-it"), false);
    // A thread's own, with nothing else of its own.
    f.ok(&["configure", "fix-it", "--nested-virtualization"]);
    assert!(
        f.ok(&["configure", "fix-it"])
            .contains(", nested virtualization (overridden), runner")
    );
    assert_eq!(nested("fix-it"), true);
    assert_eq!(nested("other"), false);
    // The repo's, and a thread that says otherwise.
    f.ok(&["configure", "--nested-virtualization"]);
    f.ok(&["configure", "fix-it", "--nested-virtualization=false"]);
    assert!(f.ok(&["configure"]).contains(", nested virtualization"));
    assert!(
        f.ok(&["configure", "fix-it"])
            .contains(", no nested virtualization (overridden), runner")
    );
    assert_eq!(nested("fix-it"), false);
    assert_eq!(nested("other"), true);
    // Its own taken away, it has the repo's again.
    f.ok(&["configure", "fix-it", "--no-nested-virtualization"]);
    assert!(
        f.ok(&["configure", "fix-it"])
            .contains(", nested virtualization, runner")
    );
    assert_eq!(nested("fix-it"), true);
    // Its sidecars' is another setting.
    assert!(!f.ok(&["sidecar", "configure"]).contains("nested"));
    f.ok(&["configure", "--no-nested-virtualization"]);
    assert_eq!(nested("other"), false);
}

#[test]
fn a_threads_configure_without_options_shows_what_its_next_bottle_gets_and_whats_its_own() {
    let mut f = started();
    assert_eq!(
        f.ok(&["configure", "fix-it"]),
        "features [tools], memory 2G, disks [/:64G], runner this machine; thread fix-it, running\n"
    );
    f.add_runner("desktop");
    f.ok(&["configure", "--runner", "desktop"]);
    assert!(f.ok(&["configure", "fix-it"]).contains("runner desktop;"));
}

#[test]
fn one_threads_memory_and_features_its_own_and_the_repos_changes_still_reach_it() {
    let f = started_with_agent();
    f.ok(&["new", "other"]);
    f.ok(&["pause", "fix-it"]);
    assert_eq!(
        f.ok(&[
            "configure",
            "fix-it",
            "--memory",
            "4G",
            "--feature",
            "jvm:version=21"
        ]),
        "Set thread fix-it: features [claude, tools, jvm:version=21 (overridden)], memory 4G (overridden), disks [/:64G], runner this machine\n"
    );
    assert_eq!(
        settings(&f),
        json!({"features": ["jvm:version=21"], "memory": "4G"})
    );
    f.ok(&["agent", "fix-it"]);
    let spec = f.record("fix-it")["spec"].clone();
    assert_eq!(
        (&spec["memory"], &spec["features"]),
        (&json!("4G"), &json!(["claude", "jvm:version=21", "tools"]))
    );
    assert_eq!(f.record("other")["spec"]["memory"], "2G");
    // The repo's changes reach it, but for what's its own: its jvm's options are its own.
    f.ok(&[
        "configure",
        "--feature",
        "python",
        "--feature",
        "jvm:version=17",
        "--disk",
        "/:50G",
    ]);
    assert_eq!(
        f.ok(&["configure", "fix-it"]).split(';').next().unwrap(),
        "features [claude, jvm:version=21 (overridden), python, tools], memory 4G (overridden), disks [/:50G], runner this machine"
    );
}

#[test]
fn no_takes_its_own_away_and_it_has_the_repos_again() {
    let f = started();
    f.ok(&[
        "configure",
        "--feature",
        "jvm:version=17",
        "--disk",
        "/:50G",
    ]);
    f.ok(&[
        "configure",
        "fix-it",
        "--feature",
        "jvm:version=21",
        "--feature",
        "python",
        "--memory",
        "8G",
        "--disk",
        "/data:10G",
        "--runner",
        "local",
    ]);
    f.ok(&[
        "configure",
        "fix-it",
        "--no-feature",
        "jvm",
        "--no-memory",
        "--no-disk",
        "/data",
        "--no-runner",
    ]);
    assert_eq!(settings(&f), json!({"features": ["python"]}));
    assert_eq!(
        f.ok(&["configure", "fix-it"]).split(';').next().unwrap(),
        "features [jvm:version=17, tools, python (overridden)], memory 2G, disks [/:50G], runner this machine"
    );
}

#[test]
fn a_feature_the_repo_gives_cant_be_taken_away() {
    let f = started();
    let out = f.bottle(&["configure", "fix-it", "--no-feature", "tools"]);
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains(
            "thread fix-it doesn't override feature tools (overridden: none); one the repo gives can't be taken away"
        ),
        "{}",
        out.stderr
    );
}

#[test]
fn its_memory_and_nested_virtualization_come_as_its_started() {
    let f = started();
    let said = f.ok(&[
        "configure",
        "fix-it",
        "--memory",
        "3G",
        "--nested-virtualization",
    ]);
    assert!(
        said.contains("It comes as the thread's next started: `bottle stop fix-it`, then `bottle start fix-it`"),
        "{said}"
    );
    assert_eq!(f.record("fix-it")["spec"]["memory"], "2G");
    assert_eq!(f.machine("fix-it")["mem"], "2048");
    f.ok(&["stop", "fix-it"]);
    // One that can't be given it starts as it was.
    let out = f.with(&["start", "fix-it"], &[("FAKE_CLI_FAIL", "resize")]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(
        out.stderr
            .contains("starts with the memory and nested virtualization it had"),
        "{}",
        out.stderr
    );
    assert_eq!(f.record("fix-it")["spec"]["memory"], "2G");
    f.ok(&["stop", "fix-it"]);
    let out = f.bottle(&["start", "fix-it"]);
    assert_eq!(f.record("fix-it")["spec"]["memory"], "3G", "{}", out.stderr);
    assert_eq!(f.record("fix-it")["spec"]["nested"], true);
    assert_eq!(f.machine("fix-it")["mem"], "3072");
    assert_eq!(f.machine("fix-it")["nested"], true);
    // The same bottle, and given it once.
    assert_eq!(f.calls("create").len(), 1);
    let given = f.calls("configure").len();
    f.ok(&["stop", "fix-it"]);
    f.ok(&["start", "fix-it"]);
    assert_eq!(f.calls("configure").len(), given);
    // More than the machine has isn't in the way of starting it.
    f.ok(&["configure", "fix-it", "--memory", "9999G"]);
    f.ok(&["stop", "fix-it"]);
    let out = f.bottle(&["start", "fix-it"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(
        out.stderr
            .contains("memory 9999G is more than this machine has"),
        "{}",
        out.stderr
    );
    assert_eq!(f.machine("fix-it")["mem"], "3072");
}

#[test]
fn a_change_to_a_thread_with_a_bottle_comes_with_its_next() {
    let f = started();
    assert!(f.ok(&["configure", "fix-it", "--disk", "/:100G"]).contains(
        "It comes with the thread's next bottle: `bottle pause fix-it`, then `bottle agent fix-it`"
    ));
    assert!(f.record("fix-it")["spec"]["disks"].is_null());
    // Nothing made.
    assert_eq!(f.calls("create").len(), 1);
}

#[test]
fn a_threads_spec_is_checked_over_the_repos() {
    let f = started();
    let out = f.bottle(&["configure", "fix-it", "--feature", "nope"]);
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains("no feature named \"nope\""),
        "{}",
        out.stderr
    );
    assert_eq!(settings(&f), json!({}));
}

#[test]
fn a_paused_threads_runner_is_set_without_starting_it() {
    let mut f = started_with_agent();
    let desktop = f.add_runner("desktop");
    f.ok(&["pause", "fix-it"]);
    assert_eq!(
        f.ok(&["configure", "fix-it", "--runner", "desktop"]),
        "Set thread fix-it: features [claude, tools], memory 2G, disks [/:64G], runner desktop (overridden)\n"
    );
    assert!(desktop.machine("fix-it").is_null());
    assert!(f.machine("fix-it").is_null());
    let rows = f.rows();
    assert_eq!(rows["fix-it"][..2], ["paused", "desktop"]);
    f.ok(&["agent", "fix-it"]);
    assert_eq!(f.record("fix-it")["runner"], "desktop");
    // `local`: this machine, whatever the repo's; --no-runner: the repo's again.
    f.ok(&["pause", "fix-it"]);
    f.ok(&["configure", "--runner", "desktop"]);
    f.ok(&["configure", "fix-it", "--runner", "local"]);
    assert!(
        f.ok(&["configure", "fix-it"])
            .contains("runner this machine (overridden);")
    );
    f.ok(&["configure", "fix-it", "--no-runner"]);
    assert!(f.ok(&["configure", "fix-it"]).contains("runner desktop;"));
}

#[test]
fn a_thread_with_a_bottle_elsewhere_is_paused_to_move() {
    let mut f = started();
    f.add_runner("desktop");
    let out = f.bottle(&["configure", "fix-it", "--runner", "desktop"]);
    assert_eq!(out.code, 1);
    assert!(
        out.stderr
            .contains("thread fix-it's bottle is on local; pause it first (`bottle pause fix-it`)"),
        "{}",
        out.stderr
    );
    assert_eq!(settings(&f), json!({}));
    // Having the repo's again, which is elsewhere, is a move too.
    f.ok(&["configure", "fix-it", "--runner", "local"]);
    f.ok(&["configure", "--runner", "desktop"]);
    assert!(
        f.bottle(&["configure", "fix-it", "--no-runner"])
            .stderr
            .contains("pause it first")
    );
}

// --- where a thread's bottles are made: the repo's runner, else the thread's own -------------

#[test]
fn a_thread_is_made_here_by_default() {
    let f = Bottle::new();
    f.ok(&["new", "fix-it"]);
    assert_eq!(f.record("fix-it")["runner"], "local");
    assert_eq!(f.machine("fix-it")["state"], "running");
}

#[test]
fn a_thread_can_be_made_on_a_runner() {
    let mut f = Bottle::new();
    let desktop = f.add_runner("desktop");
    f.ok(&["new", "fix-it", "--runner", "desktop"]);
    assert_eq!(f.record("fix-it")["runner"], "desktop");
    assert_eq!(desktop.machine("fix-it")["state"], "running");
    assert_eq!(f.rows()["fix-it"][1], "desktop");
}

#[test]
fn the_repos_runner_is_its_threads_unless_one_has_its_own() {
    let mut f = Bottle::new();
    f.add_runner("desktop");
    assert_eq!(
        f.ok(&["configure", "--runner", "desktop"]),
        "Set project's runner: desktop\n"
    );
    assert!(f.ok(&["configure"]).contains("runner desktop"));
    f.ok(&["new", "one"]);
    f.ok(&["new", "two", "--runner", "local"]);
    assert_eq!(
        (
            f.record("one")["runner"].clone(),
            f.record("two")["runner"].clone()
        ),
        (json!("desktop"), json!("local"))
    );
}

#[test]
fn no_runner_is_this_machine_again() {
    let mut f = Bottle::new();
    f.add_runner("desktop");
    f.ok(&["configure", "--runner", "desktop"]);
    assert_eq!(
        f.ok(&["configure", "--no-runner"]),
        "Set project's runner: this machine\n"
    );
    assert!(!f.ok(&["configure"]).contains("runner"));
    assert_eq!(
        f.bottle(&["configure", "--runner", "desktop", "--no-runner"])
            .code,
        2
    );
}

#[test]
fn a_paused_thread_resumes_on_the_runner_its_given() {
    let mut f = Bottle::with_agent();
    f.add_runner("desktop");
    f.ok(&["new", "fix-it"]);
    f.ok(&["pause", "fix-it"]);
    f.ok(&["agent", "fix-it", "--runner", "desktop"]);
    assert_eq!(f.record("fix-it")["runner"], "desktop");
    // And stays there: its next bottle is made there too.
    f.ok(&["pause", "fix-it"]);
    f.ok(&["shell", "fix-it"]);
    assert_eq!(f.record("fix-it")["runner"], "desktop");
}

#[test]
fn a_thread_with_a_bottle_elsewhere_is_paused_first() {
    let mut f = Bottle::with_agent();
    f.add_runner("desktop");
    f.ok(&["new", "fix-it"]);
    let out = f.bottle(&["agent", "fix-it", "--runner", "desktop"]);
    assert_ne!(out.code, 0);
    assert!(
        out.stderr
            .contains("thread fix-it's bottle is on local; pause it first (`bottle pause fix-it`)"),
        "{}",
        out.stderr
    );
    assert_eq!(f.record("fix-it")["runner"], "local");
}

// --- a home's format ----------------------------------------------------------------------

#[test]
fn a_home_in_a_newer_bottles_format_is_refused() {
    let f = started();
    assert_eq!(fs::read_to_string(f.home.join("format")).unwrap(), "1\n");
    fs::write(f.home.join("format"), "2\n").unwrap();
    let out = f.bottle(&["configure"]);
    assert_eq!(out.code, 255);
    assert!(
        out.stderr
            .contains("is in format 2, a newer bottle's than this one (1)"),
        "{}",
        out.stderr
    );
}

// --- stop and start ----------------------------------------------------------------------------

#[test]
fn a_stop_keeps_the_bottle_and_a_start_brings_it_back_with_nothing_running() {
    let f = started_with_agent();
    f.ok(&["agent", "fix-it"]);
    let out = f.ok(&["stop", "fix-it"]);
    assert!(
        out.contains("Thread fix-it is stopped. Start it with: bottle start fix-it"),
        "{out}"
    );
    assert_eq!(f.rows()["fix-it"][0], "stopped");
    // Claude's hung up, to write its conversation out, before the machine stops.
    assert!(
        f.ran("fix-it")
            .iter()
            .any(|argv| argv[..2] == ["kill", "-HUP"])
    );
    assert_eq!(f.record("fix-it")["stopped"], true);
    assert!(f.ok(&["stop", "fix-it"]).contains("is stopped already"));
    assert_eq!(f.calls("stop").len(), 1);

    let out = f.ok(&["start", "fix-it"]);
    assert!(
        out.contains("Thread fix-it is running. Work in it with"),
        "{out}"
    );
    assert_eq!(f.rows()["fix-it"][0], "running");
    assert_eq!(f.machine("fix-it")["sessions"], json!({}));
    assert!(f.record("fix-it")["stopped"].is_null());
    assert!(f.ok(&["resume", "fix-it"]).contains("is running already"));
}

#[test]
fn a_start_resumes_a_paused_thread_which_a_stop_refuses() {
    let f = started();
    f.ok(&["pause", "fix-it"]);
    let out = f.bottle(&["stop", "fix-it"]);
    assert_eq!(out.code, 1);
    assert!(
        out.stderr
            .contains("thread fix-it is paused: it has no bottle to stop"),
        "{}",
        out.stderr
    );
    f.ok(&["resume", "fix-it"]);
    assert_eq!(f.rows()["fix-it"][0], "running");
    assert_eq!(f.machine("fix-it")["sessions"], json!({}));
}

#[test]
fn a_start_that_fails_leaves_it_stopped() {
    let mut f = started();
    f.ok(&["stop", "fix-it"]);
    f.set("FAKE_CLI_FAIL", "start");
    assert_eq!(f.bottle(&["start", "fix-it"]).code, 1);
    assert_eq!(f.record("fix-it")["stopped"], true);
}

/// One thing is done to a thread at a time, whoever does it. The lock is held here as bottle serve's
/// idle snapshot would, for a while.
#[test]
fn a_stop_waits_for_whats_being_done_to_the_thread_and_says_what() {
    let f = started();
    let lock = std::fs::File::create(f.thread_dir("fix-it").join("lock")).unwrap();
    lock.lock().unwrap();
    std::io::Write::write_all(&mut &lock, b"snapshotted").unwrap();
    let done = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|scope| {
        let stopping = scope.spawn(|| {
            let out = f.bottle(&["stop", "fix-it"]);
            done.store(true, std::sync::atomic::Ordering::SeqCst);
            out
        });
        std::thread::sleep(std::time::Duration::from_secs(1));
        assert!(!done.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(f.rows()["fix-it"][0], "running");
        drop(lock);
        let out = stopping.join().unwrap();
        assert_eq!(out.code, 0, "{}", out.stderr);
        assert!(
            out.stderr
                .contains("Thread fix-it is being snapshotted: waiting for that to finish"),
            "{}",
            out.stderr
        );
    });
    assert_eq!(f.rows()["fix-it"][0], "stopped");
}
