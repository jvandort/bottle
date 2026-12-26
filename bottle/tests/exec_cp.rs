//! `bottle exec`: a command in a thread's bottle, its exit status bottle's; and `bottle cp`, into and
//! out of a thread's bottle, as `cp -r` would.

mod harness;

use std::fs;

use harness::Bottle;

fn started() -> Bottle {
    let f = Bottle::new();
    f.ok(&["new", "fix-it"]);
    f
}

#[test]
fn exec_runs_in_the_bottle_and_exits_as_the_command_does() {
    let f = started();
    f.ok(&[
        "exec",
        "fix-it",
        "--",
        "sh",
        "-c",
        "echo made > /workspace/project/made",
    ]);
    assert_eq!(
        fs::read_to_string(f.workspace("fix-it").join("made")).unwrap(),
        "made\n"
    );
    assert_eq!(f.bottle(&["exec", "fix-it", "sh", "-c", "exit 3"]).code, 3);
}

#[test]
fn a_terminal_is_given_when_its_asked_for() {
    let f = started();
    f.ok(&["exec", "-t", "fix-it", "--", "true"]);
    assert_eq!(f.execs("fix-it").last().unwrap()["tty"], true);
}

#[test]
fn exec_needs_a_command() {
    let f = started();
    let out = f.bottle(&["exec", "fix-it"]);
    assert_ne!(out.code, 0);
    assert!(out.stderr.contains("give the command"), "{}", out.stderr);
}

#[test]
fn a_thread_without_a_sidecar_has_none_to_run_in() {
    let f = started();
    assert!(
        f.bottle(&["sidecar", "exec", "fix-it", "--", "true"])
            .stderr
            .contains("has no sidecar")
    );
}

#[test]
fn cp_out_of_a_bottle_and_into_one() {
    let f = started();
    let workspace = f.workspace("fix-it");
    fs::write(workspace.join("report.txt"), "a report").unwrap();
    let out = f.tmp.join("out");
    fs::create_dir_all(&out).unwrap();
    assert_eq!(
        f.ok(&["cp", "fix-it:report.txt", &out.display().to_string()])
            .trim(),
        out.join("report.txt").display().to_string()
    );
    assert_eq!(
        fs::read_to_string(out.join("report.txt")).unwrap(),
        "a report"
    );
    let tree = f.tmp.join("fixtures");
    fs::create_dir_all(tree.join("sub")).unwrap();
    fs::write(tree.join("sub/f"), "a fixture").unwrap();
    assert_eq!(
        f.ok(&["cp", &tree.display().to_string(), "fix-it:"]).trim(),
        "fix-it:/workspace/project/fixtures"
    );
    assert_eq!(
        fs::read_to_string(workspace.join("fixtures/sub/f")).unwrap(),
        "a fixture"
    );
}

#[test]
fn one_side_names_a_thread() {
    let f = started();
    assert!(
        f.bottle(&["cp", "a", "b"])
            .stderr
            .contains("name one, THREAD:PATH")
    );
}

#[test]
fn a_sidecar_has_the_same_commands() {
    let f = started();
    assert!(
        f.bottle(&["sidecar", "cp", "fix-it:report.txt", "."])
            .stderr
            .contains("has no sidecar")
    );
    assert!(
        f.bottle(&["sidecar", "cp", "a", "b"])
            .stderr
            .contains("thread's sidecar: name one")
    );
}

/// Another repo, `other`, with nothing of bottle's in it, to run bottle in.
fn elsewhere(f: &Bottle) -> std::path::PathBuf {
    f.make_repo("other")
}

#[test]
fn a_thread_of_another_repo_is_named_with_it_wherever_its_run() {
    let f = started();
    let key = f.key();
    let name = key.rsplit_once('-').unwrap().0;
    let other = elsewhere(&f);
    // In another repo, and in none; by its repo's name, and its key.
    for (n, (cwd, repo)) in [(&other, name), (&f.tmp, name), (&other, key.as_str())]
        .into_iter()
        .enumerate()
    {
        let thread = format!("{repo}/fix-it");
        let write = format!("echo {n} > /workspace/project/made");
        f.ok_in(cwd, &["exec", &thread, "--", "sh", "-c", &write]);
        let made = f.workspace("fix-it").join("made");
        assert_eq!(fs::read_to_string(made).unwrap(), format!("{n}\n"));
        // A path here is where bottle was run, not in the thread's repo.
        let out = f.ok_in(cwd, &["cp", &format!("{thread}:made"), "here"]);
        assert_eq!(out.trim(), "here");
        assert_eq!(
            fs::read_to_string(cwd.join("here")).unwrap(),
            format!("{n}\n")
        );
        let out = f.ok_in(cwd, &["cp", "here", &format!("{thread}:back")]);
        assert_eq!(out.trim(), format!("{thread}:/workspace/project/back"));
    }
    // What's to be done next is said as it'd work there.
    let out = f.ok_in(&other, &["pause", "--force", &format!("{name}/fix-it")]);
    assert!(
        out.contains(&format!("bottle claude {name}/fix-it")),
        "{out}"
    );
}

#[test]
fn a_copy_goes_between_two_repos_threads() {
    let f = started();
    let other = elsewhere(&f);
    f.ok_in(&other, &["new", "theirs"]);
    fs::write(f.workspace("fix-it").join("report.txt"), "a report").unwrap();
    let key = f.key();
    let from = format!("{key}/fix-it:report.txt");
    f.ok_in(&other, &["cp", &from, "theirs:copied.txt"]);
    let out = f.ok(&[
        "exec",
        "other/theirs",
        "--",
        "cat",
        "/workspace/other/copied.txt",
    ]);
    assert_eq!(out, "a report");
}

#[test]
fn a_repo_or_thread_there_isnt_is_said_to_be_missing() {
    let f = started();
    let other = elsewhere(&f);
    let run = |args: &[&str]| {
        let out = f.run(args, Some(&other), "", &[]);
        assert_ne!(out.code, 0, "{args:?}");
        out.stderr
    };
    let said = run(&["exec", "nowhere/fix-it", "--", "true"]);
    assert!(said.contains("knows no repo named"), "{said}");
    let missing = format!("{}/fix-ti", f.key());
    let said = run(&["exec", &missing, "--", "true"]);
    assert!(said.contains("no thread named"), "{said}");
    // Not taken for a path here, which it would be copied to.
    let said = run(&["cp", ".", &format!("{missing}:x")]);
    assert!(said.contains("no thread named"), "{said}");
}

#[test]
fn two_repos_of_one_name_are_told_apart_by_the_thread_or_their_keys() {
    let f = started();
    let key = f.key();
    let name = key.rsplit_once('-').unwrap().0;
    fs::create_dir_all(f.tmp.join("again")).unwrap();
    let twin = f.make_repo(&format!("again/{name}"));
    f.ok_in(&twin, &["new", "only-here"]);
    let other = elsewhere(&f);
    // Only one has each.
    f.ok_in(&other, &["exec", &format!("{name}/fix-it"), "--", "true"]);
    f.ok_in(
        &other,
        &["exec", &format!("{name}/only-here"), "--", "true"],
    );
    // Both have it.
    f.ok_in(&twin, &["new", "fix-it"]);
    let both = format!("{name}/fix-it");
    let out = f.run(&["exec", &both, "--", "true"], Some(&other), "", &[]);
    assert_ne!(out.code, 0);
    assert!(
        out.stderr.contains(&format!("{key}/fix-it")),
        "{}",
        out.stderr
    );
    f.ok_in(&other, &["exec", &format!("{key}/fix-it"), "--", "true"]);
}
