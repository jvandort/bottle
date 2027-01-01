//! bottle's own bottles, end to end through `bottle`: the stand-in bottle-runner, and bottle serve for
//! real. What a thread's bottle is made of, in what order, what's rolled back when a step fails,
//! how it's started again, listed and deleted, the images it's built from, its credentials, and a
//! thread's bottle on a runner.

mod harness;

use std::fs;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use harness::{Bottle, current_slot, git_in, images_in, read_json, write_json};
use serde_json::{Value, json};

fn strs(v: &Value) -> Vec<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap().to_string())
        .collect()
}

fn workspace_script(f: &Bottle, thread: &str) -> Value {
    let scripts: Vec<Value> = f
        .execs(thread)
        .into_iter()
        .filter(|e| e["step"] == "workspace")
        .collect();
    assert_eq!(scripts.len(), 1, "{scripts:?}");
    scripts[0].clone()
}

// --- a bottle made ---------------------------------------------------------------

#[test]
fn a_thread_gets_a_bottle_made_whole() {
    let f = Bottle::new();
    f.ok(&["new", "t"]);
    let head = git_in(&f.repo, &["rev-parse", "HEAD"]);
    let record = f.record("t");
    assert_eq!(record["name"], f.bottle_name("t"));
    assert_eq!(record["status"], "ready");
    assert_eq!(record["features"], json!(["tools"]));
    assert_eq!(record["runner"], "local");
    let mounts = record["mounts"].as_array().unwrap();
    assert_eq!(
        (
            &mounts[0]["path"],
            &mounts[0]["branch"],
            mounts[0]["commit"].as_str().unwrap()
        ),
        (&json!("/workspace/project"), &json!("main"), head.as_str())
    );
    let paths: Vec<&Value> = mounts.iter().map(|m| &m["path"]).collect();
    assert_eq!(
        paths,
        [
            &json!("/workspace/project"),
            &json!("/notes"),
            &json!("/repo-notes/project"),
            &json!("/global-notes")
        ]
    );
    assert_eq!(f.machine("t")["state"], "running");
    // Started, to answer it.
    assert!(f.ok(&["serve", "stop"]).contains("Stopped bottle serve"));
}

#[test]
fn its_steps_in_order_the_record_first() {
    let f = Bottle::new();
    f.ok(&["new", "t"]);
    let machine = f.bottle_name("t");
    let order: Vec<String> = f.cli()["calls"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| (c[0] == "create" || c[0] == "start") && c[1] == machine.as_str())
        .map(|c| c[0].as_str().unwrap().to_string())
        .collect();
    assert_eq!(order, ["create", "start"]);
    assert_eq!(
        f.steps("t"),
        ["trust", "contract", "hosts", "mkdir", "workspace"]
    );
    let users: Vec<Value> = f
        .execs("t")
        .iter()
        .filter(|e| e["step"] == "hosts" || e["step"] == "mkdir")
        .map(|e| e["user"].clone())
        .collect();
    assert_eq!(users, [json!("root"), json!("root")]);
}

#[test]
fn its_machine_is_made_with_its_image_memory_objects_and_policy() {
    let f = Bottle::new();
    f.ok(&["configure", "--memory", "3G", "--disk", "/:50G"]);
    f.ok(&["new", "t"]);
    let machine = f.machine("t");
    let images = f.images();
    let image = images.last().unwrap();
    assert_eq!(image["tag"], "base-with-tools");
    assert_eq!(machine["disks"], image["disks"]);
    assert_eq!(
        machine["run"],
        json!([
            "/usr/bin/tini",
            "-s",
            "--",
            "/usr/local/bin/bottle-entrypoint",
            "true"
        ])
    );
    // All its host's CPUs, which is what it has when none are said.
    assert_eq!(
        (&machine["mem"], &machine["storage"], &machine["cpus"]),
        (&json!("3072"), &json!("50"), &Value::Null)
    );
    assert_eq!(
        (&machine["user"], &machine["workdir"], &machine["labels"]),
        (
            &json!("genie"),
            &json!("/workspace/project"),
            &json!({"thread": "t"})
        )
    );
    // The image's environment, with its own.
    let mut env = image["env"].clone();
    assert_eq!(env["LANG"], "C.UTF-8");
    env["BOTTLE_WORKDIR"] = json!("/workspace/project");
    env["BOTTLE_MIRROR_ENV"] = json!("BOTTLE_WORKDIR");
    assert_eq!(machine["env"], env);
    assert!(strs(&machine["mounts"]).contains(&format!(
        "{}/.git/objects:/mnt/objects/workspace/project:ro",
        f.repo.display()
    )));
    let routes = machine["network"]["routes"].as_array().unwrap();
    assert_eq!(routes[0]["host"], "git.bottle.internal");
    assert!(
        routes[0]["socket"]
            .as_str()
            .unwrap()
            .ends_with("services/git.sock"),
        "{routes:?}"
    );
    let cached: Vec<&Value> = machine["network"]["cache"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| &c["host"])
        .collect();
    assert!(cached.contains(&&json!("deb.debian.org")));
    assert_eq!(f.record("t")["network_version"], 4);
}

#[test]
fn its_workspace_borrows_the_repos_objects_and_serves_its_lane() {
    let f = Bottle::new();
    f.ok(&["new", "t"]);
    let script = workspace_script(&f, "t");
    assert_eq!(script["user"], "genie");
    let text = script["argv"][2].as_str().unwrap();
    for line in [
        "echo /mnt/objects/workspace/project > /workspace/project/.git/objects/info/alternates",
        "git -C /workspace/project remote add origin http://git.bottle.internal/workspace/project/origin",
        "git -C /workspace/project remote add agent http://git.bottle.internal/workspace/project/agent",
        "> /workspace/project/.git/packed-refs",
        "> \"$HOME/AGENTS.md\"",
        "running in bottle `",
    ] {
        assert!(text.contains(line), "{line} in {text}");
    }
    assert!(!text.contains("git -C /workspace/project fetch"), "{text}");
    let hosts: Vec<Value> = f
        .execs("t")
        .into_iter()
        .filter(|e| e["step"] == "hosts")
        .collect();
    assert!(
        hosts[0]["argv"][2]
            .as_str()
            .unwrap()
            .contains("192.0.2.1 git.bottle.internal")
    );
}

/// It has every object already, so it's given the refs, and a fetch finds nothing to add.
#[test]
fn its_workspace_starts_with_what_its_remotes_have() {
    let f = Bottle::new();
    let head = git_in(&f.repo, &["rev-parse", "HEAD"]);
    for r in [
        "refs/remotes/origin/main",
        "refs/remotes/origin/feature/x",
        "refs/heads/mine",
        "refs/tags/v1",
        // Another thread's lane, which isn't its to see.
        "refs/namespaces/other-out/refs/heads/theirs",
    ] {
        git_in(&f.repo, &["update-ref", r, &head]);
    }
    git_in(
        &f.repo,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
    );
    f.ok(&["new", "t"]);
    let refs = || {
        f.ok(&[
            "exec",
            "t",
            "--",
            "git",
            "-C",
            "/workspace/project",
            "for-each-ref",
            "--format=%(refname) %(objectname)",
        ])
    };
    let expected: Vec<String> = [
        "refs/heads/main",
        "refs/remotes/host/main",
        "refs/remotes/host/mine",
        "refs/remotes/origin/feature/x",
        "refs/remotes/origin/main",
        "refs/tags/v1",
    ]
    .iter()
    .map(|r| format!("{r} {head}"))
    .collect();
    assert_eq!(refs().trim().lines().collect::<Vec<_>>(), expected);
    f.ok(&["exec", "t", "--", "git", "-C", "/workspace/project", "fsck"]);
}

/// A bottle can't reach what a repo borrows, so it's refused until it has all its own objects.
#[test]
fn a_repo_that_borrows_objects_is_refused_and_told_how_to_have_its_own() {
    let f = Bottle::new();
    let lender = f.tmp.join("lender");
    let (repo, lent) = (f.repo.to_str().unwrap(), lender.to_str().unwrap());
    git_in(&f.tmp, &["clone", "-q", "--bare", repo, lent]);
    let alternates = f.repo.join(".git/objects/info/alternates");
    fs::write(&alternates, format!("{lent}/objects\n")).unwrap();
    // It has none of its own that the lender has.
    git_in(&f.repo, &["repack", "-q", "-a", "-d", "-l"]);
    git_in(&f.repo, &["prune-packed"]);
    let out = f.bottle(&["new", "t"]);
    assert_eq!(out.code, 1, "{}", out.stderr);
    assert!(out.stderr.contains("borrows objects"), "{}", out.stderr);
    assert!(f.threads().is_empty());
    // What it says to run does it, without the lender from then on.
    let told = out.stderr.split('`').find(|c| c.contains("repack"));
    let ran = std::process::Command::new("sh")
        .args(["-c", told.unwrap()])
        .output()
        .unwrap();
    assert!(ran.status.success(), "{ran:?}");
    fs::remove_dir_all(&lender).unwrap();
    git_in(&f.repo, &["fsck"]);
    f.ok(&["new", "t"]);
}

/// What's mounted may not be all of a repo that's shallow.
#[test]
fn a_shallow_repos_workspace_fetches() {
    let f = Bottle::new();
    let head = git_in(&f.repo, &["rev-parse", "HEAD"]);
    fs::write(f.repo.join(".git/shallow"), format!("{head}\n")).unwrap();
    f.ok(&["new", "t"]);
    let script = workspace_script(&f, "t");
    let text = script["argv"][2].as_str().unwrap();
    for line in [
        "git -C /workspace/project -c http.extraHeader='Bottle-No-Fetch-Through: 1' fetch -q origin\n",
        "git -C /workspace/project fetch -q host\n",
    ] {
        assert!(text.contains(line), "{line} in {text}");
    }
    assert!(
        !text.contains("/workspace/project/.git/packed-refs"),
        "{text}"
    );
}

#[test]
fn the_notes_are_fetched_not_mounted() {
    let f = Bottle::new();
    f.ok(&["new", "t"]);
    let targets: Vec<String> = strs(&f.machine("t")["mounts"])
        .iter()
        .map(|m| {
            m.trim_end_matches(":ro")
                .rsplit(':')
                .next()
                .unwrap()
                .to_string()
        })
        .collect();
    assert_eq!(targets, ["/mnt/objects/workspace/project"]);
    let text = workspace_script(&f, "t")["argv"][2]
        .as_str()
        .unwrap()
        .to_string();
    for store in ["/notes", "/repo-notes/project", "/global-notes"] {
        assert!(!text.contains(&format!("/mnt/objects{store}")), "{text}");
        // Checked out once its objects are fetched.
        let fetch = text.find(&format!("git -C {store} fetch -q")).unwrap();
        let reset = text
            .find(&format!(
                "git -C {store} -c checkout.workers=0 reset -q --hard"
            ))
            .unwrap();
        assert!(fetch < reset, "{text}");
    }
    // At once, in the background, and waited for: one that fails fails the script.
    assert_eq!(text.matches("fetching=\"$fetching $!\"").count(), 3);
    let waits = text.find("wait \"$pid\"").unwrap();
    let last = text.rfind("fetching=\"$fetching $!\"").unwrap();
    let workspace = text
        .find("git -C /workspace/project -c checkout.workers=0")
        .unwrap();
    assert!(last < workspace && workspace < waits, "{text}");
    // And it's there, its history and all.
    assert!(
        !f.ok(&[
            "exec",
            "t",
            "--",
            "git",
            "-C",
            "/repo-notes/project",
            "log",
            "--oneline"
        ])
        .is_empty()
    );
    // Its main tracks where it's pushed (/notes: the agent's lane) or what the user approved
    // (theirs: host), whether or not that's there yet; /workspace/project's tracks nothing.
    let upstream = |path: &str| {
        let config = |key: &str| {
            f.bottle(&["exec", "t", "--", "git", "-C", path, "config", key])
                .stdout
                .trim()
                .to_string()
        };
        (config("branch.main.remote"), config("branch.main.merge"))
    };
    let tracks = |remote: &str| (remote.to_string(), "refs/heads/main".to_string());
    assert_eq!(upstream("/notes"), tracks("agent"));
    assert_eq!(upstream("/repo-notes/project"), tracks("host"));
    assert_eq!(upstream("/global-notes"), tracks("host"));
    assert_eq!(
        upstream("/workspace/project"),
        (String::new(), String::new())
    );
    // And with the user's main there, git says so: host/main is fetched.
    assert_eq!(
        f.ok(&[
            "exec",
            "t",
            "--",
            "git",
            "-C",
            "/repo-notes/project",
            "rev-parse",
            "--symbolic-full-name",
            "main@{upstream}"
        ])
        .trim(),
        "refs/remotes/host/main"
    );
}

#[test]
fn a_branch_with_odd_characters_is_quoted() {
    let f = Bottle::new();
    git_in(&f.repo, &["branch", "we$rd;branch"]);
    f.ok(&["new", "t", "--from", "we$rd;branch"]);
    let script = workspace_script(&f, "t");
    assert!(
        script["argv"][2]
            .as_str()
            .unwrap()
            .contains("git init -q -b 'we$rd;branch' /workspace/project")
    );
}

#[test]
fn a_branch_it_doesnt_have_is_refused_before_anything_is_made() {
    let f = Bottle::new();
    let out = f.bottle(&["new", "t", "--from", "nope"]);
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains("has no branch or commit \"nope\""),
        "{}",
        out.stderr
    );
    assert!(f.calls("create").is_empty());
}

#[test]
fn images_are_built_once_then_kept() {
    let f = Bottle::new();
    f.ok(&["new", "t"]);
    let builds = f.cli()["builds"].clone();
    let tags: Vec<&Value> = builds
        .as_array()
        .unwrap()
        .iter()
        .map(|b| &b["tag"])
        .collect();
    assert_eq!(
        tags,
        [
            &json!("base"),
            &json!("packages-with-tools"),
            &json!("base-with-tools")
        ]
    );
    assert_eq!(builds[0]["recipe"]["from"], "debian");
    assert!(builds[0]["recipe"]["labels"].get("bottle.inputs").is_some());
    f.ok(&["new", "u"]);
    assert_eq!(f.cli()["builds"].as_array().unwrap().len(), 3);
}

#[test]
fn images_gone_since_they_were_found_are_built_again() {
    let f = Bottle::new();
    f.ok(&["new", "t"]);
    f.ok(&["delete", "t", "--yes"]);
    // As another bottle process leaves them, which found them stale.
    let out = f.with(&["new", "u"], &[("FAKE_CLI_SWEPT", "1")]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(builds(&f).len(), 6);
    let last = f.images().last().unwrap()["disks"].clone();
    assert_eq!(f.machine("u")["disks"], last);
}

/// Another disk, of `tag`, on nothing.
fn add_disk(state: &mut Value, tag: &str, labels: Value) {
    let disks = state["disks"].as_array_mut().unwrap();
    let n = disks.len();
    disks.push(
        json!({"name": format!("{tag}-added{n}"), "created": 1000 + n,
                      "size_gib": 64, "used": 0, "labels": labels}),
    );
}

/// The disks built and pulled here, by what their names say they are.
/// The disks on the stand-in that have labels: built, pulled, or added by a test, not a machine's
/// root.
fn labelled(f: &Bottle) -> Vec<Value> {
    let disks = f.cli()["disks"].as_array().unwrap().clone();
    let labelled = |d: &Value| d["labels"].as_object().is_some_and(|l| !l.is_empty());
    disks.into_iter().filter(labelled).collect()
}

fn disk_tags(f: &Bottle) -> Vec<String> {
    let disks = labelled(f);
    let tag = |d: &Value| {
        d["name"]
            .as_str()
            .unwrap()
            .rsplit_once('-')
            .unwrap()
            .0
            .to_string()
    };
    disks.iter().map(tag).collect()
}

#[test]
fn an_image_nothing_wants_is_removed_when_a_bottle_goes() {
    let f = Bottle::new();
    f.ok(&["new", "t"]);
    f.ok(&["new", "u"]);
    let mut state = f.cli();
    add_disk(
        &mut state,
        "base-with-gone",
        json!({"bottle.inputs": "old"}),
    );
    f.set_cli(&state);
    let out = f.with(&["delete", "t", "--yes"], &[]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(
        out.stderr
            .contains("Removed stale image disks: base-with-gone-"),
        "{}",
        out.stderr
    );
    // u is on the rest.
    assert_eq!(
        disk_tags(&f),
        ["debian", "base", "packages-with-tools", "base-with-tools"]
    );
    // The last thread's are what the repo's next thread would be on.
    f.ok(&["delete", "u", "--yes"]);
    assert_eq!(disk_tags(&f).len(), 4);
    let before = builds(&f).len();
    f.ok(&["new", "v"]);
    assert_eq!(builds(&f).len(), before);
}

#[test]
fn a_paused_threads_image_is_kept_and_an_archived_ones_isnt() {
    let f = Bottle::new();
    f.ok(&["new", "t"]);
    f.ok(&["pause", "t"]);
    // Its own, on an image no other bottle would be on.
    f.ok(&["configure", "t", "--feature", "cc"]);
    f.ok(&["shell", "t"]);
    f.ok(&["pause", "t"]);
    let theirs = disk_tags(&f);
    assert!(
        theirs.contains(&"base-with-cc-tools".to_string()),
        "{theirs:?}"
    );
    f.ok(&["new", "u"]);
    f.ok(&["delete", "u", "--yes"]);
    assert_eq!(disk_tags(&f), theirs);
    let before = builds(&f).len();
    f.ok(&["shell", "t"]);
    assert_eq!(builds(&f).len(), before);
    f.ok(&["pause", "t"]);
    f.ok(&["archive", "t"]);
    f.ok(&["new", "v"]);
    f.ok(&["delete", "v", "--yes"]);
    assert_eq!(
        disk_tags(&f),
        ["debian", "base", "packages-with-tools", "base-with-tools"]
    );
}

#[test]
fn the_images_bottle_image_made_are_used_as_they_are() {
    let f = Bottle::new();
    f.ok(&["new", "t"]);
    f.ok(&["delete", "t", "--yes"]);
    let before = builds(&f).len();
    // As bottle-image labelled them: everything in one label, the pulled one's reference too.
    let mut state = f.cli();
    let disks = state["disks"].as_array_mut().unwrap();
    for disk in disks.iter_mut() {
        let labels = disk["labels"].as_object().unwrap().clone();
        let (mut kept, env) = (
            serde_json::Map::new(),
            labels.get("bottle.env").or(labels.get("oci.env")),
        );
        let env: Value = serde_json::from_str(env.unwrap().as_str().unwrap()).unwrap();
        for (k, v) in &labels {
            if !k.ends_with(".env") {
                kept.insert(k.clone(), v.clone());
            }
        }
        if labels.contains_key("oci.env") {
            kept = serde_json::Map::from_iter([(
                "bottle.pulled".to_string(),
                json!("debian:trixie-slim"),
            )]);
        }
        let old = json!({"tag": "whatever", "lowers": [], "env": env, "labels": kept});
        disk["labels"] = json!({"bottle.image": old.to_string()});
    }
    f.set_cli(&state);
    f.ok(&["new", "u"]);
    assert_eq!(builds(&f).len(), before);
    let images = images_in(&f.cli());
    let env = &images.last().unwrap()["env"];
    assert_eq!(env["LANG"], "C.UTF-8", "{env}");
    // What u is on is what it was on then, with the environment it had.
    let machine = &f.cli()["machines"]
        .as_object()
        .unwrap()
        .values()
        .next()
        .unwrap()
        .clone();
    assert_eq!(machine["env"]["LANG"], "C.UTF-8", "{machine}");
    let disks = labelled(&f);
    assert!(
        disks
            .iter()
            .all(|d| d["labels"].get("bottle.image").is_none()),
        "{disks:?}"
    );
    assert!(
        disks
            .iter()
            .all(|d| d["labels"].get("bottle.inputs").is_some()),
        "{disks:?}"
    );
}

#[test]
fn a_machine_that_doesnt_trust_its_ca_in_time_is_used_all_the_same() {
    let f = Bottle::new();
    let out = f.with(&["new", "t"], &[("FAKE_CLI_FAIL", "trust")]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(
        out.stderr.contains(&format!(
            "bottle: {} doesn't trust its machine's CA yet",
            f.bottle_name("t")
        )),
        "{}",
        out.stderr
    );
    assert_eq!(f.steps("t")[..2], ["trust", "contract"]);
}

// --- rolled back -----------------------------------------------------------------

#[test]
fn a_failure_at_any_step_leaves_nothing() {
    let f = Bottle::new();
    for step in ["create", "start", "contract", "hosts", "mkdir", "workspace"] {
        let out = f.with(&["new", "t"], &[("FAKE_CLI_FAIL", step)]);
        assert_eq!(out.code, 1, "{step}: {}", out.stderr);
        assert!(
            out.stderr.contains(&format!("{step} failed")),
            "{}",
            out.stderr
        );
        assert_eq!(f.cli()["machines"], json!({}), "{step}");
        // No thread, and no lane; its notes are kept, for the next try to find.
        assert!(!f.thread_dir("t").join("current").exists(), "{step}");
        assert!(!f.thread_dir("t").join("bottles").exists(), "{step}");
        assert_eq!(git_in(&f.repo, &["remote"]), "", "{step}");
    }
}

#[test]
fn a_failed_cleanup_keeps_a_broken_record() {
    let f = Bottle::new();
    let out = f.with(&["new", "t"], &[("FAKE_CLI_FAIL", "workspace,delete")]);
    assert_eq!(out.code, 1);
    assert!(
        out.stderr
            .contains("workspace failed; cleanup also failed:"),
        "{}",
        out.stderr
    );
}

#[test]
fn one_that_doesnt_meet_the_contract_is_refused() {
    let f = Bottle::new();
    let out = f.with(
        &["new", "t"],
        &[("FAKE_CLI_MISSING", "git is installed\n/workspace exists")],
    );
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains(
            "base+tools doesn't meet the bottle contract: git is installed; /workspace exists"
        ),
        "{}",
        out.stderr
    );
    assert_eq!(f.cli()["machines"], json!({}));
}

// --- interrupted: Ctrl-C is a failure like any other, what was being made undone --------

/// `bottle new t`, interrupted as a terminal does (Ctrl-C to bottle and what it runs, its process
/// group) while the stand-in is busy at `slow`'s first step, and again once it's at `again_at`. Its
/// exit status and stderr.
fn interrupted(f: &Bottle, slow: &str, again_at: Option<&str>) -> (i32, String) {
    let mut command = Command::new(harness::BOTTLE);
    command
        .args(["new", "t"])
        .current_dir(&f.repo)
        .envs(f.env.iter().cloned())
        .env("FAKE_CLI_SLOW", slow)
        .env("FAKE_CLI_SLOW_SECONDS", "3")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let mut bottle = command.spawn().unwrap();
    let mut stderr = bottle.stderr.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        stderr.read_to_string(&mut text).unwrap();
        text
    });
    let first = slow.split(',').next();
    for step in [first, again_at].into_iter().flatten() {
        let deadline = Instant::now() + Duration::from_secs(30);
        while f.calls(step).is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        std::thread::sleep(Duration::from_millis(300)); // the stand-in, asleep
        harness::signal_group(bottle.id(), rustix::process::Signal::INT);
    }
    let status = bottle.wait().unwrap();
    (status.code().unwrap_or(-1), reader.join().unwrap())
}

#[test]
fn an_interrupted_bottle_is_rolled_back() {
    let f = Bottle::new();
    let (code, err) = interrupted(&f, "start", None);
    assert_eq!(code, 130, "{err}");
    assert!(
        err.contains("creating failed, rolling back: interrupted"),
        "{err}"
    );
    assert!(err.ends_with("bottle: error: interrupted\n"), "{err}");
    assert_eq!(f.cli()["machines"], json!({}));
    assert!(!f.thread_dir("t").join("bottles").exists());
    assert!(current_slot(&f.thread_dir("t")).is_none());
    assert_eq!(git_in(&f.repo, &["remote"]), "");
}

#[test]
fn one_interrupted_as_its_image_is_built_makes_nothing() {
    let f = Bottle::new();
    let (code, err) = interrupted(&f, "build", None);
    assert_eq!(code, 130, "{err}");
    assert!(err.ends_with("bottle: error: interrupted\n"), "{err}");
    assert_eq!(f.cli()["machines"], json!({}));
    assert!(f.calls("create").is_empty() && builds(&f).is_empty());
    assert!(!f.thread_dir("t").join("bottles").exists());
}

#[test]
fn its_rollback_isnt_interrupted() {
    let f = Bottle::new();
    let (code, err) = interrupted(&f, "start,delete", Some("delete"));
    assert_eq!(code, 130, "{err}");
    assert!(!err.contains("cleanup also failed"), "{err}");
    assert_eq!(f.cli()["machines"], json!({}));
    assert!(!f.thread_dir("t").join("bottles").exists());
}

/// `bottle new t`, interrupted as its lane's remote is made, and again as that's taken away: each of
/// those gits slow, and saying it's there.
#[test]
fn its_rollbacks_gits_arent_interrupted() {
    let mut f = Bottle::new();
    let bin = f.tmp.join("slow-git");
    fs::create_dir_all(&bin).unwrap();
    let path = f.get("PATH").unwrap().to_string();
    let script = format!(
        "#!/bin/sh\ncase \"$*\" in\n'-C {repo} config '*.receivepack*) at=making ;;\n'-C {repo} remote remove '*) at=removing ;;\nesac\n\
         if [ -n \"$at\" ]; then touch '{}'/$at; sleep 2; fi\nPATH='{path}' exec git \"$@\"\n",
        bin.display(),
        repo = f.repo.display(),
    );
    fs::write(bin.join("git"), script).unwrap();
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    fs::set_permissions(bin.join("git"), mode).unwrap();
    f.set("PATH", format!("{}:{path}", bin.display()));
    let mut command = Command::new(harness::BOTTLE);
    command
        .args(["new", "t"])
        .current_dir(&f.repo)
        .env_clear()
        .envs(f.env.iter().cloned())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .process_group(0);
    let bottle = command.spawn().unwrap();
    for at in ["making", "removing"] {
        harness::eventually(at, || bin.join(at).exists());
        harness::signal_group(bottle.id(), rustix::process::Signal::INT);
    }
    let out = bottle.wait_with_output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(130), "{err}");
    assert_eq!(git_in(&f.repo, &["remote"]), "", "{err}");
    assert!(!f.thread_dir("t").join("bottles").exists());
}

// --- a command's log -------------------------------------------------------------

/// bottle.log's records, in its home's logs/, without when and which process.
fn log(f: &Bottle) -> Vec<String> {
    fs::read_to_string(f.home.join("logs/bottle.log"))
        .unwrap()
        .lines()
        .map(|l| l.splitn(4, ' ').nth(3).unwrap_or_default().to_string())
        .collect()
}

fn seconds(line: &str, before: &str, after: &str) -> bool {
    line.strip_prefix(before)
        .and_then(|rest| rest.split_once('s'))
        .is_some_and(|(n, rest)| {
            n.split_once('.').is_some_and(|(a, b)| {
                !a.is_empty()
                    && a.chars().all(|c| c.is_ascii_digit())
                    && b.len() == 1
                    && b.chars().all(|c| c.is_ascii_digit())
            }) && rest == after
        })
}

#[test]
fn what_a_command_did_and_how_it_ended() {
    let f = Bottle::new();
    f.ok(&["new", "t"]);
    f.ok(&["delete", "t", "--yes"]);
    let log = log(&f);
    assert_eq!(log[0], "command bottle new t");
    assert!(
        log.contains(&format!(
            "bottles Creating bottle {}...",
            f.bottle_name("t")
        )),
        "{log:?}"
    );
    let created = format!(
        "bottles {}: created on local, {} at main on /workspace/project",
        f.bottle_name("t"),
        f.repo.display()
    );
    assert!(log.iter().any(|l| l.starts_with(&created)), "{log:?}");
    let at = log
        .iter()
        .position(|l| l == "command bottle delete t --yes")
        .unwrap();
    assert!(
        seconds(&log[at - 1], "command exited 0 in ", ""),
        "{}",
        log[at - 1]
    );
    assert!(log.contains(&format!("bottles {}: deleted", f.bottle_name("t"))));
    assert!(log.contains(&"threads t: deleted".to_string()));
    use std::os::unix::fs::PermissionsExt;
    let mode = fs::metadata(f.home.join("logs/bottle.log"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);
}

#[test]
fn a_slow_command_says_where_its_time_went() {
    let f = Bottle::new();
    f.ok(&["new", "t"]);
    // Fast enough: nothing.
    f.with(&["configure"], &[("BOTTLE_SLOW", "1000")]);
    assert!(
        !log(&f)
            .iter()
            .any(|l| l.starts_with("timing bottle configure")),
        "{:?}",
        log(&f)
    );
    // Slower than nothing: what it took, and each process, git's among them.
    f.with(&["configure"], &[("BOTTLE_SLOW", "0")]);
    let log = log(&f);
    let at = log
        .iter()
        .position(|l| l.starts_with("timing bottle configure: "))
        .unwrap_or_else(|| panic!("{log:?}"));
    assert!(log[at].contains("s, processes "), "{}", log[at]);
    let listed: Vec<&String> = log[at + 1..]
        .iter()
        .take_while(|l| l.starts_with("timing   +"))
        .collect();
    assert!(listed.iter().any(|l| l.contains("s git ")), "{listed:?}");
    // What a script in a bottle spent its time on.
    f.with(&["new", "slow"], &[("BOTTLE_SLOW", "0")]);
    let made = self::log(&f);
    for step in ["checking out", "writing the remotes' refs in"] {
        let listed = format!("s (in the bottle: {step} ");
        let of_workspace = |l: &String| l.contains(&listed) && l.ends_with("/workspace/project)");
        assert!(made.iter().any(of_workspace), "{made:?}");
    }
    // A long command line is cut short.
    assert!(log.iter().all(|l| l.chars().count() < 400), "{log:?}");
    // A server isn't timed: it would only grow.
    assert!(!log.iter().any(|l| l.starts_with("timing bottle serve")));
}

#[test]
fn a_failure_is_recorded_with_what_was_said() {
    let f = Bottle::new();
    f.with(&["new", "t"], &[("FAKE_CLI_FAIL", "start")]);
    let log = log(&f);
    assert!(
        log.contains(&format!(
            "bottles {}: creating failed, rolling back: start failed",
            f.bottle_name("t")
        )),
        "{log:?}"
    );
    assert!(
        seconds(log.last().unwrap(), "command failed in ", ": start failed"),
        "{log:?}"
    );
}

// --- started, listed, deleted ------------------------------------------------------

fn made() -> Bottle {
    let f = Bottle::new();
    f.ok(&["new", "t"]);
    f
}

#[test]
fn a_stopped_bottle_is_started_again_bound() {
    let f = made();
    f.set_machine("t", json!({"state": "stopped"}));
    f.ok(&["serve", "stop"]);
    let out = f.bottle(&["exec", "t", "--", "true"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    let machine = f.machine("t");
    assert_eq!(
        (&machine["state"], &machine["started"]),
        (&json!("running"), &json!(2))
    );
    assert!(machine.get("configured").is_none()); // made with its policy
    assert!(f.ok(&["serve", "stop"]).contains("Stopped bottle serve"));
}

#[test]
fn one_made_with_an_older_policy_gets_this_one_and_is_checked_again() {
    let f = made();
    let path = f
        .thread_dir("t")
        .join("bottles")
        .join(format!("{}.json", f.bottle_name("t")));
    let mut record = read_json(&path).unwrap();
    record["network_version"] = json!(0);
    write_json(&path, &record);
    f.set_machine("t", json!({"state": "stopped"}));
    f.ok(&["exec", "t", "--", "true"]);
    assert_eq!(f.machine("t")["configured"], 1);
    assert_eq!(f.record("t")["network_version"], 4);
    let steps = f.steps("t");
    assert_eq!(&steps[steps.len() - 2..], ["contract", "hosts"]);
}

#[test]
fn a_command_runs_as_genie_at_its_first_mount_and_exits_as_it_does() {
    let f = made();
    let out = f.bottle(&["exec", "t", "--", "sh", "-c", "echo out; exit 3"]);
    assert_eq!((out.code, out.stdout.as_str()), (3, "out\n"));
    let last = f.execs("t").pop().unwrap();
    assert_eq!(
        (&last["user"], &last["workdir"], &last["argv"]),
        (
            &json!("genie"),
            &json!("/workspace/project"),
            &json!(["sh", "-c", "echo out; exit 3"])
        )
    );
}

#[test]
fn listed_by_its_machines_state() {
    let f = made();
    f.ok(&["new", "u"]);
    f.set_machine("u", json!({"state": "stopped"}));
    let states = |f: &Bottle| -> Vec<(String, String)> {
        f.rows()
            .into_iter()
            .map(|(t, r)| (t, r[0].clone()))
            .collect()
    };
    assert_eq!(
        states(&f),
        [
            ("t".into(), "running".into()),
            ("u".into(), "stopped".into())
        ]
    );
    let mut state = f.cli();
    state["machines"]
        .as_object_mut()
        .unwrap()
        .remove(&f.bottle_name("u"));
    f.set_cli(&state);
    assert_eq!(f.rows()["u"][0], "missing");
}

#[test]
fn deleting_takes_every_part() {
    let f = made();
    f.ok(&["delete", "t", "--yes"]);
    assert_eq!(f.cli()["machines"], json!({}));
    assert!(!f.thread_dir("t").join("bottles").exists());
}

#[test]
fn a_failed_delete_leaves_it_broken_and_another_finishes_it() {
    let f = made();
    let out = f.with(&["delete", "t", "--yes"], &[("FAKE_CLI_FAIL", "delete")]);
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains("try again, and what's left is deleted"),
        "{}",
        out.stderr
    );
    assert_eq!(f.record("t")["status"], "broken");
    f.ok(&["delete", "t", "--yes"]);
    assert_eq!(f.cli()["machines"], json!({}));
}

// --- credentials ------------------------------------------------------------------

#[test]
fn a_feature_with_a_credential_gets_its_stand_in_never_the_credential() {
    let f = Bottle::new();
    f.ok(&["configure", "--feature", "github"]);
    let out = f.bottle(&["new", "t"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    let env = f.machine("t")["env"].as_object().unwrap().clone();
    assert!(env.values().any(|v| v == harness::STANDIN), "{env:?}");
    let image_env = f.images().last().unwrap()["env"].clone();
    let image_env = image_env.as_object().unwrap();
    let mut others: Vec<&str> = env
        .keys()
        .map(String::as_str)
        // The image's own are in its /etc/environment already.
        .filter(|k| !image_env.contains_key(*k))
        .filter(|k| *k != "BOTTLE_MIRROR_ENV")
        .collect();
    others.sort();
    assert_eq!(env["BOTTLE_MIRROR_ENV"], others.join(" "));
    assert!(
        out.stderr.contains("isn't set: `bottle auth set github`"),
        "{}",
        out.stderr
    );
    let hosts: Vec<Value> = f.machine("t")["network"]["routes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["host"].clone())
        .collect();
    assert!(hosts.contains(&json!("api.github.com")));
}

/// `bottle auth list`'s rows, by credential, its header checked.
fn auth_rows(f: &Bottle) -> std::collections::BTreeMap<String, String> {
    let out = f.ok(&["auth", "list"]);
    let mut lines = out.lines();
    assert_eq!(
        lines.next().unwrap().split_whitespace().collect::<Vec<_>>(),
        [
            "CREDENTIAL",
            "FEATURE",
            "STATUS",
            "ATTACHED",
            "TO",
            "DESCRIPTION"
        ]
    );
    lines
        .map(|l| {
            (
                l.split_whitespace().next().unwrap().to_string(),
                l.to_string(),
            )
        })
        .collect()
}

/// Whether `row`'s first columns are `words`, as `bottle auth list` spaces them.
fn starts_with_words(row: &str, words: &[&str]) -> bool {
    let mut rest = row;
    for word in words {
        let Some(after) = rest.trim_start().strip_prefix(word) else {
            return false;
        };
        if !after.starts_with(' ') {
            return false;
        }
        rest = after;
    }
    true
}

#[test]
fn credentials_are_listed_with_where_each_goes_and_whether_its_set() {
    let f = Bottle::new();
    let rows = auth_rows(&f);
    assert_eq!(
        rows.keys().collect::<Vec<_>>(),
        ["claude", "develocity", "github", "teamcity"]
    );
    assert!(
        starts_with_words(
            &rows["claude"],
            &["claude", "claude", "not", "set", "api.anthropic.com"]
        ),
        "{}",
        rows["claude"]
    );
    assert!(rows["develocity"].contains("~/.gradle/develocity/keys.properties, else not set"));
}

#[test]
fn a_credential_is_set_from_stdin_listed_then_removed() {
    let f = Bottle::new();
    let out = f.run(&["auth", "set", "claude"], None, "tok-123\n", &[]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(
        out.stdout,
        "Stored claude. Bottles with it get it when they next start.\n"
    );
    assert!(starts_with_words(
        &auth_rows(&f)["claude"],
        &["claude", "claude", "set"]
    ));
    // Never on a command line.
    assert!(
        !fs::read_to_string(f.tmp.join("keychain/argv"))
            .unwrap()
            .contains("tok-123")
    );
    assert_eq!(f.ok(&["auth", "rm", "claude"]), "Removed claude\n");
    assert_eq!(f.ok(&["auth", "remove", "claude"]), "claude wasn't set\n");
}

#[test]
fn only_a_credential_a_feature_declares() {
    let f = Bottle::new();
    let out = f.run(&["auth", "set", "nope"], None, "x", &[]);
    assert_eq!(out.code, 1);
    assert_eq!(
        out.stderr,
        "bottle: error: no feature declares a credential named \"nope\" (known: claude, develocity, github, teamcity)\n"
    );
}

#[test]
fn a_credential_it_cant_store_is_refused() {
    let f = Bottle::new();
    let out = f.run(&["auth", "set", "claude"], None, "a\"b", &[]);
    assert_eq!(out.code, 1);
    assert!(
        out.stderr
            .contains("the value is empty or has characters bottle can't store")
    );
}

/// Each check reads the Keychain, and a resume runs a dozen commands in the bottle.
#[test]
fn an_unset_credential_is_warned_of_once_a_command() {
    let f = Bottle::with_agent();
    f.ok(&["configure", "--feature", "github"]);
    f.ok(&["new", "t"]);
    f.ok(&["pause", "t"]);
    for state in ["paused", "running"] {
        let out = f.bottle(&["agent", "t"]);
        assert_eq!(out.code, 0, "{}", out.stderr);
        let warned = out
            .stderr
            .matches("isn't set: `bottle auth set github`")
            .count();
        assert_eq!(warned, 1, "{state}: {}", out.stderr);
    }
}

#[test]
fn a_bottle_whose_credential_is_set_is_told_nothing_of_it() {
    let f = Bottle::new();
    f.ok(&["configure", "--feature", "claude"]);
    f.run(&["auth", "set", "claude"], None, "tok", &[]);
    let out = f.bottle(&["new", "t"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(!out.stderr.contains("isn't set"));
    assert_eq!(
        f.machine("t")["env"]["CLAUDE_CODE_OAUTH_TOKEN"],
        harness::STANDIN
    );
}

// --- on a runner -------------------------------------------------------------------

#[test]
fn a_thread_on_a_runner_reaches_bottle_serve_from_its_start() {
    let mut f = Bottle::new();
    let box_ = f.add_runner("box");
    // Slower to connect than its machine is to start.
    let slow = [("FAKE_FORWARD_DELAY", "1500")];
    let out = f.with(&["new", "t", "--runner", "box"], &slow);
    assert_eq!(out.code, 0, "{}", out.stderr);
    let ssh = std::fs::read_to_string(box_.home.join("../../ssh.log")).unwrap();
    let at = |what: &str| ssh.lines().position(|l| l.contains(what)).expect(&ssh);
    assert!(at("(forwarded)") < at("bottle-runner\" vm start "), "{ssh}");
}

#[test]
fn a_thread_on_a_runner_that_cant_reach_bottle_serve_isnt_made_and_says_why() {
    let mut f = Bottle::new();
    let box_ = f.add_runner("box");
    let refused = [("FAKE_FORWARD_REFUSED", "1")];
    let out = f.with(&["new", "t", "--runner", "box"], &refused);
    assert_ne!(out.code, 0);
    assert!(
        out.stderr
            .contains("runner box can't reach it: mux_client_forward: forwarding request failed"),
        "{}",
        out.stderr
    );
    assert_eq!(box_.cli()["machines"], json!({}));
}

#[test]
fn a_thread_on_a_runner_is_made_there() {
    let mut f = Bottle::new();
    let box_ = f.add_runner("box");
    // A branch of origin's that main hasn't got.
    let main = git_in(&f.repo, &["rev-parse", "main"]);
    let theirs = f.commit(&f.repo, "theirs");
    git_in(
        &f.repo,
        &["update-ref", "refs/remotes/origin/theirs", &theirs],
    );
    git_in(&f.repo, &["reset", "-q", "--hard", &main]);
    let out = f.with(&["new", "t", "--runner", "box"], &[("BOTTLE_SLOW", "0")]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(f.cli()["machines"], json!({})); // nothing here
    let machine = box_.machine("t");
    assert_eq!(machine["state"], "running");
    let tags: Vec<Value> = box_.cli()["builds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["tag"].clone())
        .collect();
    assert_eq!(
        tags,
        [
            json!("base"),
            json!("packages-with-tools"),
            json!("base-with-tools")
        ]
    );
    // The repo's objects, from a mirror there brought up to date from here.
    let key = format!("project-{}", harness::path_hash(&f.repo.join(".git")));
    let mirror = box_.home.join(".bottle/git").join(format!("{key}.git"));
    assert_eq!(
        harness::git(&[
            "--git-dir",
            &mirror.display().to_string(),
            "rev-parse",
            "main"
        ]),
        git_in(&f.repo, &["rev-parse", "main"])
    );
    assert!(strs(&machine["mounts"]).contains(&format!(
        "{}/objects:/mnt/objects/workspace/project:ro",
        mirror.display()
    )));
    // Its remotes' refs, given it as one here is, their commits in the mirror. They're read before
    // it's brought up to date, so it has what they were at if they've moved since.
    let git = |args: &[&str]| {
        let all = [
            &["exec", "t", "--", "git", "-C", "/workspace/project"],
            args,
        ]
        .concat();
        f.ok(&all).trim().to_string()
    };
    assert_eq!(git(&["rev-parse", "origin/theirs"]), theirs);
    assert_eq!(
        git(&["log", "-1", "--format=%s", "origin/theirs"]),
        "theirs"
    );
    let scripts: String = box_.cli()["execs"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["step"] == "workspace")
        .map(|e| e["argv"][2].as_str().unwrap().to_string())
        .collect();
    assert!(
        !scripts.contains("git -C /workspace/project fetch"),
        "{scripts}"
    );
    let log = log(&f);
    let at = |what: &str| log.iter().position(|l| l.contains(what)).unwrap();
    assert!(
        at(" refs/remotes/origin/ refs/tags/") < at("(Copying project to runner box)"),
        "{log:?}"
    );
    // Its routes to bottle serve's sockets there, which bottle serve forwards here.
    let socket = machine["network"]["routes"][0]["socket"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        socket.starts_with(&format!("{}/.bottle/services/", box_.home.display())),
        "{socket}"
    );
    assert_eq!(f.record("t")["runner"], "box");
    assert_eq!(f.rows()["t"][1], "box");
}

#[test]
fn a_runner_with_bottles_isnt_removed() {
    let mut f = Bottle::new();
    let box_ = f.add_runner("box");
    f.ok(&["new", "t", "--runner", "box"]);
    let out = f.bottle(&["runner", "rm", "box"]);
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains(&format!(
            "runner box has bottles: {}; delete their threads first",
            f.bottle_name("t")
        )),
        "{}",
        out.stderr
    );
    let listed: Value = serde_json::from_str(&f.ok(&["runner", "ls", "--json"])).unwrap();
    assert_eq!(listed[0]["name"], "box");
    f.ok(&["delete", "t", "--yes"]);
    assert_eq!(box_.cli()["machines"], json!({}));
    f.ok(&["runner", "rm", "box"]);
}

// --- a bottle's setup script, run for real against bottle serve -----------------------

/// A thread's bottle's workspace script, run here (its paths its own) against bottle serve answering
/// its machine at git.bottle.internal: the workspace, the notes, genie's home, and the environment git
/// reaches git.bottle.internal with.
struct Workspace {
    f: Bottle,
    workspace: PathBuf,
    notes: PathBuf,
    genie: PathBuf,
    git_env: Vec<(String, String)>,
}

impl Workspace {
    fn new() -> Workspace {
        let f = Bottle::new();
        f.ok(&["new", "t"]);
        let ran = workspace_script(&f, "t");
        let mut script = ran["argv"][2].as_str().unwrap().to_string();
        let (workspace, notes, genie) = (
            f.tmp.join("workspace"),
            f.tmp.join("notes-there"),
            f.tmp.join("genie"),
        );
        fs::create_dir_all(&genie).unwrap();
        let record = f.record("t");
        let repos = [
            ("/workspace/project", f.repo.clone()),
            ("/notes", f.thread_dir("t").join("notes")),
            (
                "/repo-notes/project",
                f.home.join(f.key()).join("repo-notes"),
            ),
            ("/global-notes", f.home.join("global-notes")),
        ];
        // Each mount where it's a path here, not where it's in a remote's URL
        // (git.bottle.internal/workspace/...).
        let mut objects = Vec::new();
        for (i, mount) in record["mounts"].as_array().unwrap().iter().enumerate() {
            // One whose objects are fetched has none here to borrow.
            let Some(mounted) = mount["objects"].as_str() else {
                continue;
            };
            let path = mount["path"].as_str().unwrap();
            let repo = &repos.iter().find(|(p, _)| *p == path).unwrap().1;
            let placeholder = format!("\u{1}{i}\u{1}");
            script = script.replace(mounted, &placeholder);
            objects.push((placeholder, repo.join(".git/objects").display().to_string()));
        }
        // The shared notes' paths before /notes, whose path is in neither.
        let (repo_notes, global_notes) = (
            f.tmp.join("repo-notes-there"),
            f.tmp.join("global-notes-there"),
        );
        for (path, here) in [
            ("/workspace/project", &workspace),
            ("/repo-notes/project", &repo_notes),
            ("/global-notes", &global_notes),
            ("/notes", &notes),
        ] {
            script = script
                .replace(&format!("internal{path}/"), "\0")
                .replace(path, &here.display().to_string())
                .replace('\0', &format!("internal{path}/"));
        }
        for (placeholder, here) in &objects {
            script = script.replace(placeholder, here);
        }
        let port = harness::bridge(f.home.join("services/git.sock"), f.bottle_name("t"));
        let mut git_env = f.env.clone();
        for (k, v) in [
            ("HOME", genie.display().to_string()),
            (
                "GIT_CONFIG_GLOBAL",
                genie.join(".gitconfig").display().to_string(),
            ),
            ("GIT_CONFIG_COUNT", "1".into()),
            (
                "GIT_CONFIG_KEY_0",
                format!("url.http://127.0.0.1:{port}/.insteadOf"),
            ),
            ("GIT_CONFIG_VALUE_0", "http://git.bottle.internal/".into()),
        ] {
            git_env.retain(|(key, _)| key != k);
            git_env.push((k.into(), v));
        }
        let w = Workspace {
            workspace,
            notes,
            genie,
            git_env,
            f,
        };
        // With the stdin it had.
        let stdin = w.f.tmp.join("script-stdin");
        fs::write(&stdin, ran["stdin"].as_str().unwrap()).unwrap();
        let script = format!("exec < '{}'\n{script}", stdin.display());
        let out = w.run(&["sh", "-c", &script]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        w
    }

    fn run(&self, argv: &[&str]) -> std::process::Output {
        Command::new(argv[0])
            .args(&argv[1..])
            .current_dir(&self.f.tmp)
            .env_clear()
            .envs(std::env::vars().filter(|(k, _)| k == "PATH"))
            .envs(self.git_env.iter().cloned())
            .output()
            .unwrap()
    }
}

#[test]
fn its_workspace_checks_out_the_branch_borrowing_the_repos_objects() {
    let w = Workspace::new();
    let head = git_in(&w.f.repo, &["rev-parse", "HEAD"]);
    assert_eq!(
        git_in(&w.workspace, &["symbolic-ref", "--short", "HEAD"]),
        "main"
    );
    assert_eq!(git_in(&w.workspace, &["rev-parse", "HEAD"]), head);
    assert_eq!(
        git_in(&w.workspace, &["count-objects"]),
        "0 objects, 0 kilobytes"
    );
    assert_eq!(git_in(&w.workspace, &["status", "--porcelain"]), "");
}

#[test]
fn its_workspace_has_its_remotes() {
    let w = Workspace::new();
    assert_eq!(
        git_in(&w.workspace, &["remote"])
            .split_whitespace()
            .collect::<Vec<_>>(),
        ["agent", "host", "origin", "user"]
    );
    let remote_branches = git_in(&w.workspace, &["branch", "-r", "--format=%(refname:short)"]);
    assert!(
        remote_branches.split_whitespace().any(|b| b == "host/main"),
        "{remote_branches}"
    );
    assert_eq!(
        git_in(&w.notes, &["remote"])
            .split_whitespace()
            .collect::<Vec<_>>(),
        ["agent", "host", "user"]
    );
}

#[test]
fn its_workspace_script_writes_what_the_agent_is_told() {
    let w = Workspace::new();
    let told = fs::read_to_string(w.genie.join("AGENTS.md")).unwrap();
    assert!(
        told.contains(&format!(
            "You are `genie`, running in bottle `{}`",
            w.f.bottle_name("t")
        )),
        "{told}"
    );
    assert!(told.contains("# Thread `t`"));
}

#[test]
fn a_push_to_agent_lands_in_the_threads_lane() {
    let w = Workspace::new();
    w.f.commit(&w.workspace, "agent work");
    let commit = git_in(&w.workspace, &["rev-parse", "HEAD"]);
    let out = w.run(&[
        "git",
        "-C",
        &w.workspace.display().to_string(),
        "push",
        "-q",
        "agent",
        "main:genie/t-1",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        git_in(
            &w.f.repo,
            &["rev-parse", "refs/namespaces/t-out/refs/heads/genie/t-1"]
        ),
        commit
    );
    w.f.git(&[
        "-C",
        &w.f.repo.display().to_string(),
        "fetch",
        "-q",
        "bottle/t",
    ]);
    assert_eq!(
        git_in(&w.f.repo, &["rev-parse", "bottle/t/genie/t-1"]),
        commit
    );
}

// --- what was bottles.rs's to test in-process, from outside --------------------------

/// What a thread's bottle is told (~/AGENTS.md), as its workspace script writes it.
fn told(f: &Bottle, thread: &str) -> String {
    let script = workspace_script(f, thread)["argv"][2]
        .as_str()
        .unwrap()
        .to_string();
    let start = script.find("printf '%s' ").unwrap() + "printf '%s' ".len();
    let end = script.rfind(" > \"$HOME/AGENTS.md\"").unwrap();
    let quoted = &script[start..end];
    quoted.trim_matches('\'').replace("'\\''", "'")
}

#[test]
fn a_thread_from_a_commit_is_checked_out_detached() {
    let f = Bottle::new();
    let head = git_in(&f.repo, &["rev-parse", "HEAD"]);
    f.ok(&["new", "t", "--from", &head[..10]]);
    let mount = f.record("t")["mounts"][0].clone();
    assert_eq!(
        (&mount["branch"], mount["commit"].as_str().unwrap()),
        (&Value::Null, head.as_str())
    );
    let script = workspace_script(&f, "t")["argv"][2]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        script.contains(&format!("update-ref --no-deref HEAD {head}")),
        "{script}"
    );
    // Tracking is its creator's to set, and a thread's /workspace/project tracks nothing.
    assert!(!script.contains("git -C /workspace/project config branch."));
    let told = told(&f, "t");
    assert!(
        told.contains("- `/workspace/project` is `project`, at a detached commit."),
        "{told}"
    );
}

#[test]
fn a_threads_context_says_where_it_is_and_never_a_commit() {
    let f = Bottle::new();
    f.ok(&["new", "t"]);
    let head = git_in(&f.repo, &["rev-parse", "HEAD"]);
    let context = told(&f, "t");
    assert!(
        context.contains("  - `/workspace/project` is `project`, on the `main` branch."),
        "{context}"
    );
    assert!(
        context.contains("  - `/notes` is `notes`, on the `main` branch."),
        "{context}"
    );
    // No commits: it never goes stale.
    assert!(!context.contains(&head[..12]));
}

#[test]
fn a_machine_by_its_name_that_isnt_ours_is_left_alone() {
    let f = Bottle::new();
    let mut state = f.cli();
    state["machines"][f.bottle_name("t")] = json!({"state": "running", "started": 1});
    f.set_cli(&state);
    let out = f.bottle(&["new", "t"]);
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains(&format!(
            "a machine named {} already exists",
            f.bottle_name("t")
        )),
        "{}",
        out.stderr
    );
    assert_eq!(f.machine("t"), json!({"state": "running", "started": 1}));
    assert!(f.calls("delete").is_empty() && f.calls("create").is_empty());
}

#[test]
fn deleting_runs_nothing_in_it() {
    let f = made();
    let before = f.execs("t").len();
    f.ok(&["delete", "t", "--yes"]);
    assert_eq!(f.execs("t").len(), before);
    assert_eq!(f.cli()["machines"], json!({}));
}

#[test]
fn a_runner_there_isnt_is_refused_before_anything_is_made() {
    let f = Bottle::new();
    let out = f.bottle(&["new", "t", "--runner", "box"]);
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains(
            "no runner named \"box\"; add one with `bottle runner add box --ssh DESTINATION`"
        ),
        "{}",
        out.stderr
    );
    assert!(f.calls("create").is_empty());
}

#[test]
fn a_stopped_bottle_started_again_isnt_set_up_again() {
    let f = made();
    let steps = f.steps("t").len();
    f.set_machine("t", json!({"state": "stopped"}));
    f.ok(&["exec", "t", "--", "true"]);
    // Bottle serve's names and what the contract checked are on its disk, from when it was made.
    // Only its CA is waited for again, since a machine may get a new one as it starts.
    assert_eq!(f.steps("t")[steps..], ["trust"]);
}

#[test]
fn a_running_bottle_only_needs_bottle_serve_up() {
    let f = made();
    f.ok(&["serve", "stop"]);
    let starts = f.calls("start").len();
    f.ok(&["exec", "t", "--", "true"]);
    assert_eq!(f.calls("start").len(), starts);
    assert!(f.home.join("serve.sock").exists());
}

#[test]
fn a_bottle_unfinished_cant_be_started() {
    let f = made();
    let path = f
        .thread_dir("t")
        .join("bottles")
        .join(format!("{}.json", f.bottle_name("t")));
    let mut record = read_json(&path).unwrap();
    record["status"] = json!("broken");
    write_json(&path, &record);
    let out = f.bottle(&["exec", "t", "--", "true"]);
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains(&format!(
            "{} is broken; delete its thread to remove it (`bottle delete`)",
            f.bottle_name("t")
        )),
        "{}",
        out.stderr
    );
}

#[test]
fn a_command_bottle_runs_in_a_bottle_that_fails_says_where() {
    let f = made();
    let out = f.with(&["pause", "t"], &[("FAKE_CLI_FAIL_EXEC", "git ls-files")]);
    assert_eq!(out.code, 1);
    assert!(
        out.stderr
            .contains(&format!("`sh` in {} failed (exit 3)", f.bottle_name("t"))),
        "{}",
        out.stderr
    );
}

// --- images ----------------------------------------------------------------------------

/// The builds of images, here: each one's tag, recipe and network.
fn builds(f: &Bottle) -> Vec<Value> {
    f.cli()["builds"].as_array().unwrap().clone()
}

#[test]
fn base_is_the_base_feature_on_debian_running_bottles_entrypoint() {
    let f = made();
    let base = builds(&f)[0].clone();
    let recipe = &base["recipe"];
    // On Debian, pulled onto a disk of its own.
    assert_eq!(f.cli()["pulls"], json!(["debian:trixie-slim"]));
    assert_eq!(recipe["from"], "debian");
    assert!(
        recipe["steps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["cwd"] == "/run/bottle-build/base"),
        "{recipe}"
    );
    // Every feature's directory, sent to it.
    assert_eq!(recipe["given"]["target"], "/run/bottle-build");
    assert!(recipe["given"]["bytes"].as_u64().unwrap() > 10_000);
    assert!(recipe["labels"]["bottle.inputs"].is_string());
    // The environment a machine on it has: Debian's, and the base feature's.
    let env: Value =
        serde_json::from_str(recipe["labels"]["bottle.env"].as_str().unwrap()).unwrap();
    assert!(env["PATH"].is_string() && env["LANG"] == "C.UTF-8", "{env}");
    // The public network, its apt repositories kept, and nothing routed.
    let network = base["network"].as_object().unwrap();
    assert_eq!(network.keys().collect::<Vec<_>>(), ["cache"]);
    assert!(
        network["cache"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["host"] == "deb.debian.org")
    );
}

#[test]
fn a_combination_is_on_base_and_has_its_environment() {
    let f = made();
    let recipe = builds(&f)[1]["recipe"].clone();
    assert_eq!(recipe["from"], "base");
    let env = |n: usize| builds(&f)[n]["recipe"]["labels"]["bottle.env"].clone();
    assert_eq!(env(1), env(0));
}

#[test]
fn a_change_to_a_feature_rebuilds_its_images() {
    let mut f = Bottle::new();
    // bottle's features, a copy of them to change.
    let features = f.tmp.join("features");
    copy_tree(
        &PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/features")),
        &features,
    );
    f.set("BOTTLE_FEATURES", features.display().to_string());
    f.ok(&["new", "t"]);
    assert_eq!(builds(&f).len(), 3);
    let install = features.join("tools/install.sh");
    let mut script = fs::read_to_string(&install).unwrap();
    script.push_str("\necho changed\n");
    fs::write(&install, script).unwrap();
    f.ok(&["new", "u"]);
    let tags: Vec<Value> = builds(&f).iter().map(|b| b["tag"].clone()).collect();
    // Not its packages, which that changes nothing of.
    assert_eq!(tags[3..], [json!("base-with-tools")]);
}

/// What the apt repositories have, the stand-in curl's: `packages` in a suite of Debian's, each a name
/// and version.
fn debian_has(f: &Bottle, suite: &str, packages: &[(&str, &str)]) {
    use sha2::Digest;
    let index: String = packages
        .iter()
        .map(|(name, version)| {
            format!("Package: {name}\nArchitecture: arm64\nVersion: {version}\n\n")
        })
        .collect();
    let hash: String = sha2::Sha256::digest(index.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let dir = f.tmp.join("apt/deb.debian.org").join(suite);
    fs::create_dir_all(dir.join("main/binary-arm64")).unwrap();
    fs::write(dir.join("main/binary-arm64/Packages"), &index).unwrap();
    let release = format!(
        "SHA256:\n {hash} {} main/binary-arm64/Packages\n",
        index.len()
    );
    fs::write(dir.join("InRelease"), release).unwrap();
}

/// A bottle whose images say they have sudo 1.9-1 and tini 0.19-1, from repositories that have those.
fn with_packages() -> Bottle {
    let mut f = Bottle::new();
    f.set("FAKE_APT", f.tmp.join("apt").display().to_string());
    for (suite, packages) in [
        (
            "debian/dists/trixie",
            &[("sudo", "1.9-1"), ("tini", "0.19-1")][..],
        ),
        ("debian/dists/trixie-updates", &[]),
        ("debian-security/dists/trixie-security", &[]),
    ] {
        debian_has(&f, suite, packages);
    }
    installed(
        &f,
        "ii  sudo arm64 1.9-1\nii  tini arm64 0.19-1\nrc  old arm64 1",
    );
    f
}

/// What dpkg-query says in the next builds.
fn installed(f: &Bottle, packages: &str) {
    let mut state = f.cli();
    state["says"] = json!(packages);
    f.set_cli(&state);
}

const SECURITY: &str = "debian-security/dists/trixie-security";

#[test]
fn packages_out_of_date_are_updated_in_their_stage_and_the_rest_built_on_it() {
    let f = with_packages();
    f.ok(&["new", "t"]);
    let before = f.images();
    // Nothing newer: nothing's built.
    f.ok(&["new", "u"]);
    assert_eq!(builds(&f).len(), 3);

    debian_has(
        &f,
        SECURITY,
        &[("sudo", "1.9-1+deb13u2"), ("not-installed", "9")],
    );
    installed(&f, "ii  sudo arm64 1.9-1+deb13u2\nii  tini arm64 0.19-1");
    let out = f.with(&["new", "v"], &[]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    let said = "Updating localhost/bottle/packages:with-tools: sudo 1.9-1 to 1.9-1+deb13u2...";
    assert!(out.stderr.contains(said), "{}", out.stderr);
    let made = builds(&f);
    let tags: Vec<&Value> = made[3..].iter().map(|b| &b["tag"]).collect();
    assert_eq!(tags, ["packages-with-tools", "base-with-tools"]);
    let recipe = &made[3]["recipe"];
    assert_eq!(recipe["update"], "packages-with-tools");
    assert!(recipe.get("from").is_none() && recipe.get("pull").is_none());
    assert_eq!(
        recipe["labels"]["bottle.updates-tried"],
        "sudo=1.9-1+deb13u2"
    );
    // As many disks as there were, base's the same one, and the bottle's on the new ones.
    let disks = |images: &[Value], tag: &str| {
        images.iter().rev().find(|i| i["tag"] == tag).unwrap()["disks"].clone()
    };
    let after = f.images();
    let (old, new) = (
        disks(&before, "base-with-tools"),
        disks(&after, "base-with-tools"),
    );
    assert_eq!(new.as_array().unwrap().len(), old.as_array().unwrap().len());
    assert_eq!((&new[0], &new[1]), (&old[0], &old[1]));
    assert_ne!(new[2], old[2]);
    assert_eq!(new[2], disks(&after, "packages-with-tools")[2]);
    // The old ones stay for the bottles on them, and go with the last.
    let tagged = |tag: &str| f.images().iter().filter(|i| i["tag"] == tag).count();
    assert_eq!(tagged("packages-with-tools"), 2);
    f.ok(&["delete", "t", "--yes"]);
    assert_eq!(tagged("packages-with-tools"), 2);
    f.ok(&["delete", "u", "--yes"]);
    assert_eq!(tagged("packages-with-tools"), 1);

    f.ok(&["new", "w"]);
    assert_eq!(builds(&f).len(), 5);
}

#[test]
fn an_update_apt_holds_back_is_tried_once() {
    let f = with_packages();
    f.ok(&["new", "t"]);
    debian_has(&f, SECURITY, &[("sudo", "1.9-2")]);
    f.ok(&["new", "u"]);
    assert_eq!(builds(&f).len(), 5); // still 1.9-1, as dpkg-query says
    f.ok(&["new", "v"]);
    assert_eq!(builds(&f).len(), 5);
    debian_has(&f, SECURITY, &[("sudo", "1.9-3")]);
    f.ok(&["new", "w"]);
    assert_eq!(builds(&f).len(), 7);
}

#[test]
fn an_update_that_failed_to_get_its_image_built_is_finished_by_the_next_bottle() {
    let f = with_packages();
    f.ok(&["new", "t"]);
    // The packages were updated since, in another disk, and the image isn't on it.
    let mut state = f.cli();
    let disks = state["disks"].as_array_mut().unwrap();
    let packages = disks.iter().find(|d| {
        let name = d["name"].as_str().unwrap();
        name.starts_with("packages-with-tools-")
    });
    let mut another = packages.unwrap().clone();
    another["name"] = json!("packages-with-tools-another");
    another["created"] = json!(1000);
    disks.push(another);
    f.set_cli(&state);
    f.ok(&["new", "u"]);
    let made = builds(&f);
    assert_eq!(made.len(), 4);
    assert_eq!(made[3]["tag"], "base-with-tools");
}

#[test]
fn an_index_is_fetched_once_and_a_repository_that_doesnt_answer_is_said() {
    let f = with_packages();
    f.ok(&["new", "t"]); // builds, and doesn't need to know
    f.ok(&["new", "u"]);
    let log = f.tmp.join("apt/asked");
    fs::write(&log, "").unwrap();
    f.ok(&["new", "v"]);
    let asked = fs::read_to_string(&log).unwrap();
    assert_eq!(asked.lines().count(), 3, "{asked}");
    assert!(
        asked.lines().all(|l| l.starts_with("304 https://")),
        "{asked}"
    );

    // Offline: the bottle's made from the image there is.
    fs::rename(f.tmp.join("apt/deb.debian.org"), f.tmp.join("apt/gone")).unwrap();
    let out = f.with(&["new", "w"], &[]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(
        out.stderr.contains("couldn't check for newer packages") && out.stderr.contains("404"),
        "{}",
        out.stderr
    );
    assert_eq!(builds(&f).len(), 3);
}

#[test]
fn a_bottle_without_features_has_its_base_updated() {
    // A sidecar, given none.
    let mut f = with_packages();
    let box_ = f.add_runner("box");
    let mut state = box_.cli();
    state["says"] = f.cli()["says"].clone();
    fs::create_dir_all(box_.state_path().parent().unwrap()).unwrap();
    fs::write(box_.state_path(), state.to_string()).unwrap();
    f.ok(&["new", "t"]);
    f.ok(&["sidecar", "configure", "t", "--runner", "box"]);
    let again = || {
        f.ok(&["pause", "t"]);
        f.ok(&["shell", "t"]);
        box_.cli()["builds"].as_array().unwrap().clone()
    };
    assert_eq!(again().len(), 1);
    debian_has(&f, SECURITY, &[("sudo", "1.9-2")]);
    let made = again();
    assert_eq!(made.len(), 2);
    assert_eq!(made[1]["tag"], "base");
    assert_eq!(made[1]["recipe"]["update"], "base");
}

/// The test repo's own feature, `definition` with an install.sh, committed on its branch.
fn repo_feature(f: &Bottle, definition: Value) {
    let dir = f.repo.join(".bottle/feature");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("devcontainer-feature.json"),
        definition.to_string(),
    )
    .unwrap();
    fs::write(dir.join("install.sh"), "#!/bin/sh\necho the repo's\n").unwrap();
    let repo = f.repo.display().to_string();
    f.git(&["-C", &repo, "add", "-A"]);
    f.git(&["-C", &repo, "commit", "-q", "-m", "its feature"]);
}

#[test]
fn a_repos_own_feature_is_in_its_bottles_image_with_what_it_needs() {
    let f = Bottle::new();
    repo_feature(
        &f,
        json!({"dependsOn": {"rust": {"targets": "x86_64-unknown-linux-musl"}},
               "customizations": {"bottle": {"apt": {
                   "architectures": ["amd64"], "packages": ["musl-dev:amd64"]}}}}),
    );
    f.ok(&["new", "t"]);
    let built = builds(&f).last().unwrap().clone();
    let tag = built["tag"].as_str().unwrap();
    assert!(tag.ends_with(&format!("repo-{}", f.key())), "{tag}");
    let recipe = &built["recipe"];
    // What it depends on is the bottle's, as if the spec had asked; it isn't.
    let recorded = f.record("t")["features"].clone();
    assert!(
        recorded
            .as_array()
            .unwrap()
            .contains(&json!("rust:targets=x86_64-unknown-linux-musl")),
        "{recorded}"
    );
    let steps = recipe["steps"].as_array().unwrap();
    let packages = &builds(&f)[1]["recipe"];
    assert!(
        packages["steps"][0]["run"][2]
            .as_str()
            .unwrap()
            .contains("dpkg --add-architecture amd64"),
        "{packages}"
    );
    // The last but for what no longer trusts the builds' CA.
    assert_eq!(steps[steps.len() - 2]["cwd"], "/run/bottle-build/repo");
    // Given the features bottle ships and the repo's, together.
    let given = |recipe: &Value| recipe["given"]["bytes"].as_u64().unwrap();
    assert!(given(recipe) > given(&builds(&made())[0]["recipe"]));
    // Kept, by the cleanup after it.
    assert!(
        f.images().iter().any(|i| i["tag"] == tag),
        "{:?}",
        f.images()
    );
}

#[test]
fn a_repos_feature_is_rebuilt_when_it_changes_and_not_when_the_repo_does() {
    let f = Bottle::new();
    repo_feature(
        &f,
        json!({"customizations": {"bottle": {"apt": {"packages": ["jq"]}}}}),
    );
    f.ok(&["new", "t"]);
    let before = builds(&f).len();
    f.commit(&f.repo, "unrelated");
    f.ok(&["new", "u"]);
    assert_eq!(builds(&f).len(), before);
    repo_feature(
        &f,
        json!({"customizations": {"bottle": {"apt": {"packages": ["curl"]}}}}),
    );
    f.ok(&["new", "v"]);
    let after = builds(&f);
    // Its packages, and the rest of it.
    assert_eq!(after.len(), before + 2);
    assert_eq!(after.last().unwrap()["tag"], builds(&f)[before - 1]["tag"]);
}

#[test]
fn a_repos_feature_cant_take_credentials_or_options_the_spec_contradicts() {
    let f = Bottle::new();
    repo_feature(&f, json!({"dependsOn": {"github": {}}}));
    let out = f.bottle(&["new", "t"]);
    assert_eq!(out.code, 1);
    assert!(out.stderr.contains("has credentials"), "{}", out.stderr);
    assert!(f.calls("create").is_empty());

    let f = Bottle::new();
    f.ok(&[
        "configure",
        "--feature",
        "rust:targets=wasm32-unknown-unknown",
    ]);
    repo_feature(
        &f,
        json!({"dependsOn": {"rust": {"targets": "x86_64-unknown-linux-musl"}}}),
    );
    let out = f.bottle(&["new", "t"]);
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains("targets=wasm32-unknown-unknown"),
        "{}",
        out.stderr
    );
}

/// The tags of the images here.
fn image_tags(f: &Bottle) -> Vec<String> {
    f.images()
        .iter()
        .map(|i| i["tag"].as_str().unwrap().to_string())
        .collect()
}

/// The tag of the test repo's bottles' image, with bottle's `tools` and its own feature.
fn repo_tag(f: &Bottle) -> String {
    format!("base-with-tools-repo-{}", f.key())
}

#[test]
fn a_repos_image_is_kept_while_a_thread_wants_it_and_cleanup_after_others() {
    let f = Bottle::new();
    repo_feature(
        &f,
        json!({"customizations": {"bottle": {"apt": {"packages": ["jq"]}}}}),
    );
    f.ok(&["new", "t"]);
    f.ok(&["new", "w"]);
    f.ok(&["pause", "w"]);
    // Cleaned up after on delete, and after another repo's build: neither is its concern while w
    // will resume on it.
    f.ok(&["delete", "t", "--yes"]);
    let other = f.make_repo("other");
    f.ok_in(&other, &["new", "u"]);
    f.ok_in(&other, &["delete", "u", "--yes"]);
    assert!(
        image_tags(&f).contains(&repo_tag(&f)),
        "{:?}",
        image_tags(&f)
    );
    // Its next bottle uses it as it is.
    let before = builds(&f).len();
    f.ok(&["new", "v"]);
    assert_eq!(builds(&f).len(), before);
}

#[test]
fn a_repos_image_goes_with_the_repo() {
    let f = Bottle::new();
    repo_feature(
        &f,
        json!({"customizations": {"bottle": {"apt": {"packages": ["jq"]}}}}),
    );
    f.ok(&["new", "t"]);
    f.ok(&["delete", "t", "--yes"]);
    // bottle forgets the repo: its directory, and the record in it, gone.
    fs::remove_dir_all(f.home.join(f.key())).unwrap();
    let other = f.make_repo("other");
    f.ok_in(&other, &["new", "u"]);
    f.ok_in(&other, &["delete", "u", "--yes"]);
    assert!(
        !image_tags(&f).contains(&repo_tag(&f)),
        "{:?}",
        image_tags(&f)
    );
}

#[test]
fn a_repos_image_is_stale_when_a_feature_bottle_ships_changes_under_it() {
    let mut f = Bottle::new();
    let features = f.tmp.join("features");
    copy_tree(
        &PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/features")),
        &features,
    );
    f.set("BOTTLE_FEATURES", features.display().to_string());
    repo_feature(
        &f,
        json!({"customizations": {"bottle": {"apt": {"packages": ["jq"]}}}}),
    );
    f.ok(&["new", "t"]);
    let install = features.join("tools/install.sh");
    let mut script = fs::read_to_string(&install).unwrap();
    script.push_str("\necho changed\n");
    fs::write(&install, script).unwrap();
    f.ok(&["delete", "t", "--yes"]);
    assert!(
        !image_tags(&f).contains(&repo_tag(&f)),
        "{:?}",
        image_tags(&f)
    );
    // And the next bottle builds it again, from both.
    f.ok(&["new", "u"]);
    assert_eq!(builds(&f).last().unwrap()["tag"], repo_tag(&f));
}

#[test]
fn a_feature_bottle_ships_named_repo_is_refused() {
    let mut f = Bottle::new();
    let features = f.tmp.join("features");
    copy_tree(
        &PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/features")),
        &features,
    );
    copy_tree(&features.join("tools"), &features.join("repo"));
    f.set("BOTTLE_FEATURES", features.display().to_string());
    repo_feature(&f, json!({}));
    let out = f.bottle(&["new", "t"]);
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains("no feature bottle ships may have"),
        "{}",
        out.stderr
    );
}

fn copy_tree(from: &std::path::Path, to: &std::path::Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).unwrap();
        }
    }
}

#[test]
fn base_isnt_a_feature_to_ask_for() {
    let f = Bottle::new();
    let out = f.bottle(&["configure", "--feature", "base"]);
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains("base is in every bottle"),
        "{}",
        out.stderr
    );
}

#[test]
fn a_builds_output_says_when_each_line_came() {
    let f = Bottle::new();
    let out = f.bottle(&["new", "t"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    let stamped = |l: &str| {
        l.strip_prefix('[')
            .and_then(|l| l.split_once("s] installing "))
            .is_some_and(|(time, _)| time.parse::<f64>().is_ok())
    };
    assert!(out.stderr.lines().any(stamped), "{}", out.stderr);
}

#[test]
fn each_builds_output_is_kept_in_a_log_of_its_own_however_it_ends() {
    let f = Bottle::new();
    let logs = || {
        let mut logs: Vec<_> = std::fs::read_dir(f.home.join("logs/builds"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        logs.sort();
        logs.iter()
            .map(|p| std::fs::read_to_string(p).unwrap())
            .collect::<Vec<_>>()
    };
    let out = f.with(&["new", "t"], &[("FAKE_CLI_FAIL", "build")]);
    assert_eq!(out.code, 1);
    let failed = logs();
    assert_eq!(failed.len(), 1);
    assert!(
        failed[0].starts_with("Building localhost/bottle/base:latest\n"),
        "{}",
        failed[0]
    );
    assert!(
        failed[0].contains("the image build failed") && failed[0].contains("s] Ended: "),
        "{}",
        failed[0]
    );
    f.ok(&["new", "t"]);
    let all = logs();
    assert_eq!(all.len(), 1 + builds(&f).len());
    assert_eq!(all[0], failed[0]);
    let last = all.last().unwrap();
    assert!(last.contains("s] installing "), "{last}");
    assert!(last.contains("s] Ended: built"), "{last}");
}

#[test]
fn a_build_that_fails_makes_nothing() {
    let f = Bottle::new();
    let out = f.with(&["new", "t"], &[("FAKE_CLI_FAIL", "build")]);
    assert_eq!(out.code, 1);
    assert!(
        out.stderr
            .contains("building localhost/bottle/base:latest: /bin/sh -c"),
        "{}",
        out.stderr
    );
    assert!(f.calls("create").is_empty());
    // Not its machine either, nor any image, but for Debian's, which was pulled.
    assert_eq!(f.cli()["machines"], json!({}));
    assert_eq!(f.images(), Vec::<Value>::new());
}
