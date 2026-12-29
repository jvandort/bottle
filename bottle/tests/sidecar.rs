//! A thread's sidecar: a bottle of its own on a runner of its own, made and deleted with the
//! thread's, which that one ssh-es to. On the stand-in bottle-runner, here and on runner desktop.

mod harness;

use harness::{Bottle, Runner, argv};
use serde_json::{Value, json};

/// A thread fix-it, and runner desktop, which has room for a big sidecar.
struct Sidecar {
    f: Bottle,
    desktop: Runner,
    bottle: String,
    sidecar: String,
}

impl Sidecar {
    fn new() -> Sidecar {
        let mut f = Bottle::new();
        // What the runner says it has: room for 32G and 64G sidecars.
        f.set("FAKE_CLI_MEMORY", "131072");
        let desktop = f.add_runner("desktop");
        f.ok(&["new", "fix-it"]);
        let bottle = f.bottle_name("fix-it");
        let sidecar = format!("{bottle}-sidecar");
        Sidecar {
            f,
            desktop,
            bottle,
            sidecar,
        }
    }

    fn give_it_one(&self) {
        self.f.ok(&[
            "sidecar",
            "configure",
            "fix-it",
            "--runner",
            "desktop",
            "--feature",
            "jvm:version=21",
            "--memory",
            "32G",
        ]);
    }

    /// Given one, paused and resumed: its sidecar made.
    fn with_one() -> Sidecar {
        let s = Sidecar::new();
        s.give_it_one();
        s.f.ok(&["pause", "fix-it"]);
        s.f.ok(&["claude", "fix-it"]);
        s
    }

    fn thread_sidecar(&self) -> Value {
        self.f.thread("fix-it")["sidecar"].clone()
    }

    fn sidecar_record(&self) -> Value {
        self.f.bottle_record("fix-it", &self.sidecar)
    }

    /// The machines there are, here and on desktop.
    fn machines(&self) -> Vec<String> {
        let mut all: Vec<String> = self.f.cli()["machines"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        all.extend(
            self.desktop.cli()["machines"]
                .as_object()
                .unwrap()
                .keys()
                .cloned(),
        );
        all.sort();
        all
    }

    /// The thread's bottle's ssh grants, by name: the bottle each is.
    fn grants(&self) -> Value {
        let record = self.f.record("fix-it");
        record["ssh"]
            .as_array()
            .unwrap()
            .iter()
            .map(|g| (g["name"].as_str().unwrap().to_string(), g["bottle"].clone()))
            .collect::<serde_json::Map<_, _>>()
            .into()
    }

    fn state(&self) -> String {
        self.f.rows()["fix-it"][0].clone()
    }
}

#[test]
fn given_one_while_it_runs_it_has_it_at_once() {
    let s = Sidecar::new();
    let bottle = s.f.record("fix-it");
    let made = s.f.calls("create").len();
    let out = s.f.ok(&[
        "sidecar",
        "configure",
        "fix-it",
        "--runner",
        "desktop",
        "--memory",
        "32G",
    ]);
    assert!(
        out.contains("Set thread fix-it's sidecar: features [], memory 32G (overridden), disks [/:64G], runner desktop (overridden)"),
        "{out}"
    );
    assert!(out.contains("It's there now, as `ssh sidecar`"), "{out}");
    assert_eq!(
        s.thread_sidecar(),
        json!({"runner": "desktop", "memory": "32G"})
    );
    assert_eq!(s.desktop.machine_named(&s.sidecar)["state"], "running");
    assert_eq!(s.grants(), json!({"sidecar": s.sidecar}));
    // The thread's bottle is the one it was, and neither stopped nor made again.
    assert_eq!(s.f.record("fix-it")["id"], bottle["id"]);
    assert_eq!(s.f.calls("create").len(), made);
    assert!(s.f.calls("stop").is_empty());
    // It reaches it by name, let in, and ~/BOTTLE.md says so, to whatever reads it next.
    let ran: Vec<String> =
        s.f.execs("fix-it")
            .iter()
            .map(|e| e["argv"][2].as_str().unwrap_or_default().to_string())
            .collect();
    assert!(ran.iter().any(|r| r.contains("192.0.2.2 sidecar")));
    assert!(ran.iter().any(|r| r.contains("known_hosts")));
    let told = ran.last().unwrap();
    assert!(
        told.contains("BOTTLE.md") && told.contains("## Your sidecar"),
        "{told}"
    );
    s.f.ok(&["sidecar", "exec", "fix-it", "--", "true"]);
}

#[test]
fn one_that_cant_be_made_leaves_the_thread_as_it_was_and_add_tries_again() {
    let s = Sidecar::new();
    let before = s.f.record("fix-it");
    let give = [
        "sidecar",
        "configure",
        "fix-it",
        "--runner",
        "desktop",
        "--memory",
        "32G",
    ];
    // Not made, then made and not let in to.
    for fail in [format!("create:{}", s.sidecar), "hosts".into()] {
        let out = s.f.with(&give, &[("FAKE_CLI_FAIL", &fail)]);
        assert_ne!(out.code, 0, "{fail}");
        assert!(
            out.stderr
                .contains("`bottle sidecar add fix-it` tries again"),
            "{}",
            out.stderr
        );
        assert_eq!(s.machines(), std::slice::from_ref(&s.bottle), "{fail}");
        assert_eq!(s.f.record("fix-it")["ssh"], before["ssh"], "{fail}");
        assert_eq!(s.f.record("fix-it")["context"], before["context"], "{fail}");
        assert_eq!(s.state(), "running");
        // What it's to have is kept.
        assert_eq!(s.thread_sidecar()["memory"], "32G");
    }
    let out = s.f.ok(&["sidecar", "add", "fix-it"]);
    assert!(out.contains("It's there now"), "{out}");
    assert_eq!(s.sidecar_record()["spec"]["memory"], "32G");
    assert_eq!(s.grants(), json!({"sidecar": s.sidecar}));
    // There, it isn't made again.
    let made = s.desktop.calls("create").len();
    let out = s.f.ok(&["sidecar", "add", "fix-it"]);
    assert!(out.contains("Thread fix-it has a sidecar"), "{out}");
    assert_eq!(s.desktop.calls("create").len(), made);
}

#[test]
fn one_thats_there_is_never_replaced_or_deleted_under_a_running_thread() {
    let s = Sidecar::with_one();
    let id = s.sidecar_record()["id"].clone();
    let out = s.f.ok(&[
        "sidecar",
        "configure",
        "fix-it",
        "--memory",
        "64G",
        "--feature",
        "tools",
    ]);
    assert!(
        out.contains("Its memory and nested virtualization come as it's next started: `bottle sidecar stop fix-it`, then `bottle sidecar start fix-it`")
            && out.contains("The rest comes with the thread's next bottle: `bottle pause fix-it`"),
        "{out}"
    );
    let same = |memory: &str| {
        assert_eq!(s.sidecar_record()["id"], id);
        assert_eq!(s.sidecar_record()["spec"]["memory"], memory);
        assert_eq!(
            s.sidecar_record()["spec"]["features"],
            json!(["jvm:version=21"])
        );
        assert_eq!(s.desktop.machine_named(&s.sidecar)["state"], "running");
    };
    same("32G");
    // Its memory comes with a stop and a start, the rest not.
    s.f.ok(&["stop", "fix-it"]);
    s.f.ok(&["start", "fix-it"]);
    same("64G");
    assert_eq!(s.desktop.machine_named(&s.sidecar)["mem"], "65536");
    // Taken away, it's there till a pause.
    let out = s.f.ok(&["sidecar", "remove", "fix-it"]);
    assert!(out.contains("with the thread's next bottle"), "{out}");
    same("64G");
    s.f.ok(&["pause", "fix-it"]);
    assert!(s.desktop.machine_named(&s.sidecar).is_null());
}

#[test]
fn a_stopped_thread_given_one_has_it_as_its_started() {
    let s = Sidecar::new();
    s.f.ok(&["stop", "fix-it"]);
    let out =
        s.f.ok(&["sidecar", "configure", "fix-it", "--runner", "desktop"]);
    assert!(
        out.contains("It comes as the thread's started: `bottle start fix-it`"),
        "{out}"
    );
    assert!(s.desktop.machine_named(&s.sidecar).is_null());
    assert_eq!(s.state(), "stopped");
    s.f.ok(&["start", "fix-it"]);
    assert_eq!(s.desktop.machine_named(&s.sidecar)["state"], "running");
    assert_eq!(s.grants(), json!({"sidecar": s.sidecar}));
}

#[test]
fn a_resume_makes_it_first_and_the_threads_bottle_ssh_es_to_it() {
    let s = Sidecar::with_one();
    let sidecar = s.sidecar_record();
    assert_eq!(sidecar["runner"], "desktop");
    assert_eq!(sidecar["spec"]["features"], json!(["jvm:version=21"]));
    assert_eq!(sidecar["spec"]["memory"], "32G");
    assert_eq!(s.desktop.machine_named(&s.sidecar)["state"], "running");
    // Made first: the thread's bottle is let in to it, which needs it there.
    assert_eq!(s.grants(), json!({"sidecar": s.sidecar}));
    // The thread's repos and remotes, pushes included: its lane is the thread's.
    let bottle = s.f.record("fix-it");
    let paths: Vec<&Value> = sidecar["mounts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| &m["path"])
        .collect();
    assert_eq!(
        paths,
        [
            &json!("/workspace/project"),
            &json!("/notes"),
            &json!("/repo-notes/project"),
            &json!("/global-notes")
        ]
    );
    let remotes = |r: &Value| -> Vec<Value> {
        r["mounts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["remotes"].clone())
            .collect()
    };
    assert_eq!(remotes(&sidecar), remotes(&bottle));
    assert!(
        sidecar["mounts"][0]["remotes"]
            .as_array()
            .unwrap()
            .contains(&json!({"name": "agent", "fetch": "ns/fix-it-out", "push": "ns/fix-it-out"}))
    );
    let context = bottle["context"].as_str().unwrap();
    assert!(context.contains("A push from there lands in this thread's lane"));
    assert!(context.contains("`ssh sidecar` reaches this thread's sidecar"));
    assert!(
        context.contains("32G of memory and features `jvm:version=21`"),
        "{context}"
    );
    assert!(
        sidecar["context"]
            .as_str()
            .unwrap()
            .contains("This bottle is the sidecar of thread `fix-it`")
    );
}

#[test]
fn a_pause_deletes_it_and_a_delete_too() {
    let s = Sidecar::with_one();
    s.f.ok(&["pause", "fix-it"]);
    assert!(s.desktop.machine_named(&s.sidecar).is_null());
    s.f.ok(&["claude", "fix-it"]);
    s.f.ok(&["delete", "fix-it", "--yes"]);
    assert!(s.machines().is_empty(), "{:?}", s.machines());
}

#[test]
fn it_starts_with_the_thread() {
    let s = Sidecar::with_one();
    s.desktop
        .set_machine_named(&s.sidecar, json!({"state": "stopped"}));
    s.f.set_machine("fix-it", json!({"state": "stopped"}));
    s.f.ok(&["shell", "fix-it"]);
    assert_eq!(s.desktop.machine_named(&s.sidecar)["state"], "running");
}

#[test]
fn a_repos_sidecars_have_what_it_says_but_for_what_a_thread_says_itself() {
    let s = Sidecar::new();
    let configure = |args: &[&str]| s.f.ok(&[&["sidecar", "configure"][..], args].concat());
    assert_eq!(
        configure(&[]).trim(),
        "features [], memory 2G, disks [/:64G], runner none"
    );
    // With no runner of the repo's for them, one has to be said.
    let refused = s.f.bottle(&["sidecar", "add", "fix-it"]);
    assert!(
        refused.stderr.contains("--runner RUNNER"),
        "{}",
        refused.stderr
    );
    configure(&[
        "--runner",
        "desktop",
        "--memory",
        "32G",
        "--feature",
        "tools",
    ]);
    configure(&["--nested-virtualization"]);
    let repos =
        "features [tools], memory 32G, disks [/:64G], nested virtualization, runner desktop";
    assert_eq!(configure(&[]).trim(), repos);
    // Kept, whatever else of the repo's is changed.
    s.f.ok(&["configure", "--memory", "3G"]);
    assert_eq!(configure(&[]).trim(), repos);

    let made = || {
        s.f.bottle(&["pause", "fix-it"]);
        s.f.ok(&["claude", "fix-it"]);
        s.desktop.cli()["machines"][&s.sidecar].clone()
    };
    // None is given one by it.
    assert_eq!(made(), Value::Null);
    s.f.ok(&["sidecar", "add", "fix-it"]);
    assert_eq!(s.thread_sidecar(), json!({}));
    assert_eq!(s.f.rows()["fix-it"][2], "desktop");
    let one = made();
    assert_eq!(one["nested"], true);
    // The thread's own bottle has what's said of that, and nothing has been.
    assert_eq!(s.f.cli()["machines"][&s.bottle]["nested"], false);

    // What the thread says itself is over it, and the rest is still the repo's.
    configure(&["fix-it", "--memory", "64G", "--nested-virtualization=false"]);
    configure(&["--feature", "jvm:version=21"]);
    let shown = configure(&["fix-it"]);
    assert!(
        shown.starts_with("features [jvm:version=21, tools], memory 64G (overridden), disks [/:64G], no nested virtualization (overridden), runner desktop;"),
        "{shown}"
    );
    assert_eq!(made()["nested"], false);
    configure(&["--no-nested-virtualization"]);
    assert!(!configure(&[]).contains("nested"));

    // One whose runner was the repo's, and isn't any more: the thread goes on without.
    configure(&["--no-runner"]);
    s.f.bottle(&["pause", "fix-it"]);
    let on = s.f.bottle(&["claude", "fix-it"]);
    assert_eq!(on.code, 0, "{}", on.stderr);
    assert!(on.stderr.contains("it has no runner"), "{}", on.stderr);
}

#[test]
fn the_sidecar_commands_ask_for_a_thread_rather_than_pick_one() {
    let s = Sidecar::new();
    for command in ["add", "remove", "shell"] {
        let out = s.f.bottle(&["sidecar", command]);
        assert_eq!(out.code, 2, "{command}: {}", out.stderr);
        assert!(out.stderr.contains("THREAD"), "{command}: {}", out.stderr);
    }
}

#[test]
fn configured_as_the_repos_spec_is_shown_and_removed() {
    let mut s = Sidecar::new();
    s.f.add_runner("big");
    assert_eq!(
        s.f.ok(&["sidecar", "configure", "fix-it"]).trim(),
        "Thread fix-it has no sidecar"
    );
    s.give_it_one();
    s.f.ok(&[
        "sidecar",
        "configure",
        "fix-it",
        "--feature",
        "tools",
        "--memory",
        "64G",
        "--disk",
        "/:100G",
    ]);
    assert_eq!(
        s.f.ok(&["sidecar", "configure", "fix-it"]).trim(),
        format!(
            "features [jvm:version=21 (overridden), tools (overridden)], memory 64G (overridden), \
             disks [/:100G (overridden)], runner desktop (overridden); bottle {}, running",
            s.sidecar
        )
    );
    assert_eq!(s.f.rows()["fix-it"][2], "desktop");
    s.f.ok(&[
        "sidecar",
        "configure",
        "fix-it",
        "--no-feature",
        "jvm",
        "--no-disk",
        "/",
        "--runner",
        "big",
    ]);
    assert_eq!(
        s.thread_sidecar(),
        json!({"runner": "big", "features": ["tools"], "memory": "64G"})
    );
    let out =
        s.f.bottle(&["sidecar", "configure", "fix-it", "--no-runner"]);
    assert!(
        out.stderr
            .contains("`bottle sidecar remove fix-it` takes it away"),
        "{}",
        out.stderr
    );
    s.f.ok(&["sidecar", "remove", "fix-it"]);
    assert!(s.thread_sidecar().is_null());
    assert_eq!(
        s.f.ok(&["sidecar", "configure", "fix-it"]).trim(),
        "Thread fix-it has no sidecar"
    );
}

#[test]
fn a_new_one_needs_a_runner_and_a_spec_bottle_takes() {
    let s = Sidecar::new();
    let out =
        s.f.bottle(&["sidecar", "configure", "fix-it", "--memory", "8G"]);
    assert!(
        out.stderr
            .contains("give it one with `bottle sidecar configure fix-it --runner RUNNER ...`"),
        "{}",
        out.stderr
    );
    let out = s.f.bottle(&[
        "sidecar",
        "configure",
        "fix-it",
        "--runner",
        "desktop",
        "--feature",
        "nope",
    ]);
    assert!(
        out.stderr.contains("no feature named \"nope\""),
        "{}",
        out.stderr
    );
    assert!(s.thread_sidecar().is_null());
}

#[test]
fn a_restore_that_fails_leaves_it_paused_with_neither_bottle() {
    let s = Sidecar::new();
    s.give_it_one();
    s.f.ok(&["pause", "fix-it"]);
    let out = s.f.with(
        &["claude", "fix-it"],
        &[(
            "FAKE_CLI_FAIL_EXEC",
            "find . -mindepth 1 -maxdepth 1 -exec rm -rf",
        )],
    );
    assert_eq!(out.code, 1, "{}", out.stderr);
    assert!(s.machines().is_empty(), "{:?}", s.machines());
}

#[test]
fn a_resume_that_fails_leaves_it_paused_with_neither_bottle() {
    let s = Sidecar::new();
    s.give_it_one();
    s.f.ok(&["pause", "fix-it"]);
    // The sidecar made, then the thread's bottle not.
    let out = s.f.with(
        &["claude", "fix-it"],
        &[("FAKE_CLI_FAIL", &format!("create:{}", s.bottle))],
    );
    assert_ne!(out.code, 0);
    assert_eq!(s.state(), "paused");
    assert!(s.machines().is_empty(), "{:?}", s.machines());
    s.f.ok(&["claude", "fix-it"]);
    assert_eq!(s.machines(), [s.bottle.clone(), s.sidecar.clone()]);
}

#[test]
fn a_resume_goes_on_without_a_sidecar_it_cant_make() {
    let s = Sidecar::new();
    s.give_it_one();
    s.f.ok(&["pause", "fix-it"]);
    let out = s.f.with(
        &["claude", "fix-it"],
        &[("FAKE_CLI_FAIL", &format!("create:{}", s.sidecar))],
    );
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(
        out.stderr
            .contains("thread fix-it goes on without its sidecar ("),
        "{}",
        out.stderr
    );
    assert_eq!(s.grants(), json!({}));
    assert!(
        !s.f.record("fix-it")["context"]
            .as_str()
            .unwrap()
            .contains("ssh sidecar")
    );
    assert!(
        s.f.bottle(&["sidecar", "shell", "fix-it"])
            .stderr
            .contains("is without its sidecar: `bottle sidecar add fix-it` makes it")
    );
}

#[test]
fn one_left_when_it_was_taken_away_is_deleted_with_the_next_bottle() {
    let s = Sidecar::with_one();
    s.desktop.power(false);
    // Left on its runner.
    let out = s.f.bottle(&["pause", "fix-it"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    s.f.ok(&["sidecar", "remove", "fix-it"]);
    let out = s.f.bottle(&["claude", "fix-it"]);
    assert!(
        out.stderr
            .contains("old sidecar is left on a runner that's off"),
        "{}",
        out.stderr
    );
    assert_eq!(s.machines(), std::slice::from_ref(&s.sidecar));
    s.desktop.power(true);
    s.f.ok(&["claude", "fix-it"]);
    assert_eq!(s.machines(), std::slice::from_ref(&s.bottle));
    assert_eq!(s.grants(), json!({}));
}

#[test]
fn a_failed_resume_says_why_though_its_sidecar_isnt_deleted() {
    let s = Sidecar::new();
    s.give_it_one();
    s.f.ok(&["pause", "fix-it"]);
    let fail = format!("create:{},delete:{}", s.bottle, s.sidecar);
    let out = s.f.with(&["claude", "fix-it"], &[("FAKE_CLI_FAIL", &fail)]);
    assert_ne!(out.code, 0);
    let said: Vec<&str> = out.stderr.lines().collect();
    let cleanup = said[said.len() - 2];
    assert!(
        cleanup.starts_with("bottle: ") && cleanup.contains(&s.sidecar),
        "{}",
        out.stderr
    );
    assert!(
        said[said.len() - 1].contains("create failed"),
        "{}",
        out.stderr
    );
}

#[test]
fn its_runner_turned_off_holds_nothing_up() {
    let s = Sidecar::with_one();
    s.desktop.power(false);
    let row = s.f.table("THREAD").remove(0);
    // Its root's there, how much of it is used unknown.
    assert_eq!(row["SIDECAR"], "desktop (unreachable) ?/64G", "{row:?}");
    let out = s.f.bottle(&["claude", "fix-it"]);
    assert!(out.stderr.contains("didn't start"), "{}", out.stderr);
    // A pause leaves it there, and a resume goes on without it.
    let out = s.f.bottle(&["pause", "fix-it"]);
    assert!(
        out.stderr.contains(&format!(
            "{}, is left on runner desktop, which is off",
            s.sidecar
        )),
        "{}",
        out.stderr
    );
    assert!(!s.desktop.machine_named(&s.sidecar).is_null());
    let out = s.f.bottle(&["claude", "fix-it"]);
    assert!(
        out.stderr.contains(
            "goes on without its sidecar (its old one is on runner desktop, which is off)"
        ),
        "{}",
        out.stderr
    );
    assert_eq!(s.grants(), json!({}));
    assert!(
        s.f.bottle(&["claude", "fix-it"])
            .stderr
            .contains("is without its sidecar: `bottle sidecar add fix-it` makes it")
    );
    // Back on: the next bottle has it, the old one gone first.
    s.desktop.power(true);
    let gone = |s: &Sidecar| {
        let deletes = s.desktop.calls("delete");
        deletes.iter().filter(|c| c[1] == s.sidecar).count()
    };
    let before = gone(&s);
    s.f.ok(&["pause", "fix-it"]);
    s.f.ok(&["claude", "fix-it"]);
    assert_eq!(s.grants(), json!({"sidecar": s.sidecar}));
    assert_eq!(gone(&s), before + 1);
    assert_eq!(
        s.f.table("THREAD")[0]["SIDECAR"],
        "desktop (running) 0B/64G"
    );
}

#[test]
fn shell_only_while_the_thread_runs() {
    let s = Sidecar::new();
    assert!(
        s.f.bottle(&["sidecar", "shell", "fix-it"])
            .stderr
            .contains("has no sidecar")
    );
    s.give_it_one();
    s.f.ok(&["sidecar", "shell", "fix-it"]);
    s.f.ok(&["pause", "fix-it"]);
    assert!(
        s.f.bottle(&["sidecar", "shell", "fix-it"])
            .stderr
            .contains("thread fix-it is paused")
    );
    // Nothing made or started for it.
    assert!(s.desktop.machine_named(&s.sidecar).is_null());
    s.f.ok(&["claude", "fix-it"]);
    s.f.set_machine("fix-it", json!({"state": "stopped"}));
    assert!(
        s.f.bottle(&["sidecar", "shell", "fix-it"])
            .stderr
            .contains("thread fix-it is stopped")
    );
    s.f.ok(&["shell", "fix-it"]);
    s.f.ok(&["sidecar", "shell", "fix-it"]);
    assert_eq!(
        s.desktop.ran(&s.sidecar).last().unwrap(),
        &argv(&["bash", "-l"])
    );
}

#[test]
fn its_name_is_at_an_address_of_its_own_and_its_keys_are_exchanged() {
    let s = Sidecar::with_one();
    let execs = |cli: Value, machine: &str| -> Vec<Value> {
        cli["execs"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["machine"] == machine)
            .cloned()
            .collect()
    };
    let here = execs(s.f.cli(), &s.bottle);
    let there = execs(s.desktop.cli(), &s.sidecar);
    let hosts = here.iter().rfind(|e| e["step"] == "hosts").unwrap();
    assert!(
        hosts["argv"][2]
            .as_str()
            .unwrap()
            .contains("192.0.2.2 sidecar"),
        "{hosts}"
    );
    let script = |e: &Value| e["argv"][2].as_str().unwrap_or_default().to_string();
    // The thread's bottle makes its key, as genie; the sidecar says its host key, as root.
    let made = here
        .iter()
        .rfind(|e| script(e).contains("id_ed25519"))
        .unwrap();
    assert_eq!(made["user"], "genie");
    let host = there
        .iter()
        .rfind(|e| script(e).contains("ssh_host_ed25519_key"))
        .unwrap();
    assert_eq!(host["user"], "root");
    // That key let in there; that host key known here, by the name it's reached as.
    let let_in = there
        .iter()
        .rfind(|e| script(e).contains("authorized_keys"))
        .unwrap();
    assert_eq!(
        let_in["stdin"],
        format!("ssh-ed25519 KEY-OF-{}\n", s.bottle)
    );
    let known = here
        .iter()
        .rfind(|e| script(e).contains("known_hosts"))
        .unwrap();
    assert_eq!(
        known["stdin"],
        format!("sidecar ssh-ed25519 HOSTKEY-OF-{}\n", s.sidecar)
    );
}

#[test]
fn a_stop_stops_it_too_and_a_start_starts_it() {
    let s = Sidecar::with_one();
    s.f.ok(&["stop", "fix-it"]);
    assert_eq!(s.state(), "stopped");
    assert_eq!(s.desktop.machine_named(&s.sidecar)["state"], "stopped");
    s.f.ok(&["start", "fix-it"]);
    assert_eq!(s.state(), "running");
    assert_eq!(s.desktop.machine_named(&s.sidecar)["state"], "running");
}

#[test]
fn it_alone_is_stopped_and_started_with_the_memory_it_now_has() {
    let s = Sidecar::with_one();
    let id = s.sidecar_record()["id"].clone();
    let state = || s.desktop.machine_named(&s.sidecar)["state"].clone();
    let started = s.f.machine("fix-it")["started"].clone();
    let said =
        s.f.ok(&["sidecar", "configure", "fix-it", "--memory", "64G"]);
    assert!(said.contains("It comes as it's next started"), "{said}");
    assert!(
        s.f.ok(&["sidecar", "stop", "fix-it"])
            .contains("is stopped. Start it with: bottle sidecar start fix-it")
    );
    assert_eq!(state(), "stopped");
    assert!(
        s.f.ok(&["sidecar", "stop", "fix-it"])
            .contains("is stopped already")
    );
    // What attaches to the thread leaves it so, and says so.
    let out = s.f.bottle(&["claude", "fix-it"]);
    assert!(
        out.stderr
            .contains("sidecar is stopped: `bottle sidecar start fix-it` starts it"),
        "{}",
        out.stderr
    );
    assert_eq!(state(), "stopped");
    s.f.ok(&["sidecar", "start", "fix-it"]);
    assert_eq!(state(), "running");
    assert_eq!(s.desktop.machine_named(&s.sidecar)["mem"], "65536");
    assert_eq!(s.sidecar_record()["id"], id);
    assert!(
        s.f.ok(&["sidecar", "start", "fix-it"])
            .contains("is running already")
    );
    // The thread ran on through it all.
    assert_eq!(s.f.machine("fix-it")["started"], started);
    assert_eq!(s.state(), "running");

    // A command that runs in it starts it, and so does the thread's own start.
    s.f.ok(&["sidecar", "configure", "fix-it", "--memory", "32G"]);
    s.f.ok(&["sidecar", "stop", "fix-it"]);
    s.f.ok(&["sidecar", "exec", "fix-it", "--", "true"]);
    assert_eq!(state(), "running");
    assert_eq!(s.desktop.machine_named(&s.sidecar)["mem"], "32768");
    s.f.ok(&["sidecar", "stop", "fix-it"]);
    s.f.ok(&["stop", "fix-it"]);
    let out = s.f.bottle(&["sidecar", "start", "fix-it"]);
    assert!(
        out.stderr.contains("thread fix-it is stopped"),
        "{}",
        out.stderr
    );
    s.f.ok(&["start", "fix-it"]);
    assert_eq!(state(), "running");
}

#[test]
fn one_a_thread_hasnt_got_is_neither_stopped_nor_started() {
    let s = Sidecar::new();
    for (command, why) in [
        ("stop", "has no sidecar to stop"),
        ("start", "has no sidecar; give it one"),
    ] {
        let out = s.f.bottle(&["sidecar", command, "fix-it"]);
        assert_ne!(out.code, 0);
        assert!(out.stderr.contains(why), "{}", out.stderr);
    }
}

/// The disks of images on desktop.
fn images_on_desktop(s: &Sidecar) -> usize {
    let disks = s.desktop.cli()["disks"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    disks
        .iter()
        .filter(|d| d["labels"].get("bottle.inputs").is_some())
        .count()
}

#[test]
fn its_image_is_kept_while_its_thread_is_paused_and_goes_when_its_taken_away() {
    let s = Sidecar::with_one();
    s.f.ok(&["pause", "fix-it"]);
    // Anything built there sweeps.
    let mut state = s.desktop.cli();
    state["disks"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({
        "name": "stale", "created": 1, "size_gib": 64, "used": 0,
        "labels": {"bottle.inputs": "old"}}));
    harness::write_json(&s.desktop.state_path(), &state);
    let before = images_on_desktop(&s);
    s.f.ok(&["claude", "fix-it"]);
    s.f.ok(&["pause", "fix-it"]);
    assert_eq!(images_on_desktop(&s), before - 1);
    s.f.ok(&["sidecar", "remove", "fix-it"]);
    // It goes with the next sweep there.
    s.f.ok(&["runner", "attach", "desktop"]);
    assert_eq!(images_on_desktop(&s), 0);
}

/// Whether bottle has a record of fix-it's sidecar, a machine of it on desktop, and its root there.
fn sidecar_is_there(s: &Sidecar) -> (bool, bool, bool) {
    let record =
        s.f.thread_dir("fix-it")
            .join("bottles")
            .join(format!("{}.json", s.sidecar));
    let state = s.desktop.cli();
    (
        record.exists(),
        state["machines"].get(&s.sidecar).is_some(),
        (state["disks"].as_array().unwrap())
            .iter()
            .any(|d| d["name"] == s.sidecar.as_str()),
    )
}

/// Left on desktop by a pause while desktop was off.
fn left_by_a_pause() -> Sidecar {
    let s = Sidecar::with_one();
    s.desktop.power(false);
    let out = s.f.bottle(&["pause", "fix-it"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(
        out.stderr.contains("is left on runner desktop"),
        "{}",
        out.stderr
    );
    s.desktop.power(true);
    assert_eq!(sidecar_is_there(&s), (true, true, true));
    s
}

#[test]
fn one_left_by_a_pause_goes_when_its_runner_is_attached() {
    let s = left_by_a_pause();
    let out = s.f.bottle(&["runner", "attach", "desktop"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    let said = format!(
        "Deleted {}, thread fix-it's sidecar, left on runner desktop",
        s.sidecar
    );
    assert!(out.stderr.contains(&said), "{}", out.stderr);
    assert_eq!(sidecar_is_there(&s), (false, false, false));
    // The thread resumes as any paused one does, with a sidecar made again.
    s.f.ok(&["claude", "fix-it"]);
    assert_eq!(sidecar_is_there(&s), (true, true, true));
}

#[test]
fn one_left_by_a_pause_goes_with_the_next_sweep_on_its_runner() {
    let s = left_by_a_pause();
    // Another thread's bottle there: an image built for it, and a sweep.
    s.f.ok(&["new", "other", "--runner", "desktop"]);
    assert_eq!(sidecar_is_there(&s), (false, false, false));
}
