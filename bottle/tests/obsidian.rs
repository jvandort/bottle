//! A thread's notes, opened in Obsidian from the TUI (stand-ins for `open`, `pgrep` and `osascript`).

mod harness;

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use harness::{Bottle, git_in, read_json};
use serde_json::{Value, json};

fn started() -> Bottle {
    let f = Bottle::new();
    f.ok(&["new", "fix-it"]);
    f
}

fn vault(f: &Bottle) -> PathBuf {
    f.thread_dir("fix-it").join("notes")
}

/// `x` on the thread's row, and `said`, a word of what the TUI then says, waited for.
fn open(f: &Bottle, said: &str) {
    let steps: &[(&[u8], &[u8])] = &[(b"proposals", b"x"), (said.as_bytes(), b"q")];
    let (code, out) = f.on_terminal(&[], steps);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains(said), "{out}");
}

#[test]
fn it_says_where_the_vault_is_without_obsidian() {
    let f = started();
    open(&f, &vault(&f).display().to_string());
}

/// Stand-ins for `open` (Obsidian is installed), `pgrep` (it's running, or not) and `osascript`
/// (quitting it works); each logs its arguments. Obsidian's list of vaults is `vaults`: None for
/// none, else as written. Its log, and where the list is.
fn obsidian(f: &mut Bottle, vaults: Option<&str>, running: bool) -> (PathBuf, PathBuf) {
    let log = f.tmp.join("commands");
    let flag = f.tmp.join("obsidian-running");
    if running {
        fs::write(&flag, "").unwrap();
    }
    let flag = flag.display().to_string();
    for (name, body) in [
        ("open", String::new()),
        ("pgrep", format!("[ -e {flag} ]")),
        ("osascript", format!("rm -f {flag}")),
    ] {
        let script = f.tmp.join(name);
        fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '{name} %s\\n' \"$*\" >> {}\n{body}\n",
                log.display()
            ),
        )
        .unwrap();
        Command::new("chmod")
            .arg("+x")
            .arg(&script)
            .status()
            .unwrap();
        f.set(
            &format!("BOTTLE_{}", name.to_uppercase()),
            script.display().to_string(),
        );
    }
    let config = f.tmp.join("obsidian/obsidian.json");
    if let Some(vaults) = vaults {
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        fs::write(&config, vaults).unwrap();
    }
    f.set("BOTTLE_OBSIDIAN_CONFIG", config.display().to_string());
    (log, config)
}

fn opened(log: &PathBuf) -> Vec<String> {
    fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter(|l| l.starts_with("open obsidian:"))
        .map(|l| l.trim_start_matches("open ").to_string())
        .collect()
}

#[test]
fn the_vault_has_obsidians_folder_and_git_ignores_it() {
    let f = started();
    assert!(vault(&f).join(".obsidian").is_dir());
    assert_eq!(
        git_in(&vault(&f), &["status", "--porcelain", "--ignored=no"]),
        ""
    );
}

#[test]
fn notes_open_a_vault_obsidian_knows_by_its_id() {
    let mut f = started();
    let vaults = json!({"vaults": {
        // A vault around it isn't it.
        "0f0f0f0f0f0f0f0f": {"path": f.tmp, "ts": 1},
        "a1b2c3d4e5f6a7b8": {"path": vault(&f), "ts": 1},
    }, "theme": "x"});
    let (log, config) = obsidian(&mut f, Some(&vaults.to_string()), false);
    let before = fs::read_to_string(&config).unwrap();
    open(&f, "Opened");
    assert_eq!(opened(&log), ["obsidian://open?vault=a1b2c3d4e5f6a7b8"]);
    assert_eq!(fs::read_to_string(&config).unwrap(), before);
}

#[test]
fn adding_a_vault_drops_those_bottle_added_that_are_gone() {
    let mut f = started();
    let gone = f.home.join("project-0123/old-thread/notes");
    let elsewhere = f.tmp.join("not-bottles");
    let vaults = json!({"vaults": {
        "1111111111111111": {"path": gone, "ts": 1},
        // Not bottle's to tidy, there or not.
        "2222222222222222": {"path": elsewhere, "ts": 1},
    }});
    let (_, config) = obsidian(&mut f, Some(&vaults.to_string()), false);
    open(&f, "Opened");
    let vaults = read_json(&config).unwrap()["vaults"].clone();
    let vaults = vaults.as_object().unwrap();
    assert!(!vaults.contains_key("1111111111111111"), "{vaults:?}");
    assert!(vaults.contains_key("2222222222222222"), "{vaults:?}");
    assert_eq!(vaults.len(), 2, "{vaults:?}");
}

#[test]
fn notes_add_a_vault_obsidian_doesnt_know_and_open_it() {
    for vaults in [
        None,
        Some(json!({})),
        Some(json!({"0f0f0f0f0f0f0f0f": {"path": "/elsewhere", "ts": 1}})),
    ] {
        let mut f = started();
        let written = vaults
            .as_ref()
            .map(|v| json!({"vaults": v, "theme": "x"}).to_string());
        let (log, config) = obsidian(&mut f, written.as_deref(), false);
        open(&f, "Opened");
        let listed = read_json(&config).unwrap();
        let added: Vec<&String> = listed["vaults"]
            .as_object()
            .unwrap()
            .iter()
            .filter(|(_, v)| v["path"] == json!(vault(&f)))
            .map(|(id, _)| id)
            .collect();
        assert_eq!(added.len(), 1, "{listed}");
        let added = added[0];
        assert!(
            added.len() == 16
                && added
                    .chars()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
            "{added}"
        );
        assert!(listed["vaults"][added]["ts"].is_u64());
        for (id, other) in vaults
            .as_ref()
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
        {
            assert_eq!(&listed["vaults"][id], other);
        }
        if vaults.is_some() {
            // The rest of it is kept.
            assert_eq!(listed["theme"], "x");
        }
        assert_eq!(opened(&log), [format!("obsidian://open?vault={added}")]);
    }
}

#[test]
fn a_running_obsidian_is_quit_first_unasked() {
    let mut f = started();
    let (log, config) = obsidian(
        &mut f,
        Some(&json!({"vaults": {}, "theme": "x"}).to_string()),
        true,
    );
    open(&f, "Opened");
    let commands: Vec<String> = fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(String::from)
        .collect();
    let quit_at = commands
        .iter()
        .position(|c| c.starts_with("osascript"))
        .unwrap();
    let open_at = commands
        .iter()
        .position(|c| c.starts_with("open obsidian:"))
        .unwrap();
    assert!(quit_at < open_at);
    assert_eq!(
        read_json(&config).unwrap()["vaults"]
            .as_object()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn an_obsidian_json_bottle_doesnt_understand_is_left_alone() {
    for written in [
        "not json".to_string(),
        json!({"vaults": []}).to_string(),
        json!(["x"]).to_string(),
    ] {
        let mut f = started();
        let (log, config) = obsidian(&mut f, Some(&written), false);
        open(&f, "expects,");
        assert_eq!(fs::read_to_string(&config).unwrap(), written);
        assert_eq!(opened(&log), ["obsidian://choose-vault"]);
    }
}
