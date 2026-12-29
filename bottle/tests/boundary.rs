//! What's in which crate, by what each depends on:
//!
//! - bottle-engine runs machines, and builds their images, by running bottle-runner, never by linking
//!   it: it depends on nothing of it but bottle-formats, the types of what they say to each other.
//! - bottle is what asks the engine for things: the CLI, bottle serve, and git's hooks. The engine
//!   can't name them, as it's what they depend on, and has nothing for a terminal, nor prints. It
//!   tells its Task's watcher how it goes (engine/src/task.rs).
//! - bottle-runner has bottle-vm (and its agent's client), bottle-disk, bottle-build, and bottle-oci, and nothing of bottle's own.
//! - bottle-build makes disks with bottle-vm's machines. bottle-oci knows registries alone.
//! - bottle-vm, and the rest of vm/, knows machines and disks, and not what they're for: none of it
//!   depends on builds, registries, or bottle-runner.
//!
//! Libraries that several use (serde, sha2) are fine.

use std::fs;
use std::path::Path;

/// The crates of this repo that the one in `dir` depends on.
fn ours(dir: &Path) -> Vec<String> {
    let manifest = fs::read_to_string(dir.join("Cargo.toml")).unwrap();
    let (mut section, mut found) = ("", Vec::new());
    for line in manifest.lines().map(str::trim) {
        if line.starts_with('[') {
            section = line;
        } else if section.contains("dependencies") {
            let name = line.split(['=', '.', ' ']).next().unwrap_or_default();
            if name == "bottle" || name.starts_with("bottle-") {
                found.push(name.to_string());
            }
        }
    }
    found
}

#[test]
fn bottle_depends_on_none_of_what_its_runner_has_but_their_formats() {
    let bottle = Path::new(env!("CARGO_MANIFEST_DIR"));
    assert_eq!(ours(bottle), ["bottle-engine", "bottle-formats"]);
    assert_eq!(ours(&bottle.join("engine")), ["bottle-formats"]);
    let build = ["bottle-formats", "bottle-disk", "bottle-vm"];
    assert_eq!(ours(&bottle.join("build")), build);
    assert_eq!(ours(&bottle.join("oci")), [""; 0]);
    let runner = [
        "bottle-agent-client",
        "bottle-formats",
        "bottle-build",
        "bottle-disk",
        "bottle-oci",
        "bottle-vm",
    ];
    assert_eq!(ours(&bottle.join("runner")), runner);
}

#[test]
fn the_vm_depends_on_none_of_bottles() {
    let vm = Path::new(env!("CARGO_MANIFEST_DIR")).join("../vm");
    let mut seen = 0;
    for entry in fs::read_dir(vm).unwrap() {
        let dir = entry.unwrap().path();
        if dir.join("Cargo.toml").exists() {
            let ours = ours(&dir);
            for above in ["bottle", "bottle-build", "bottle-oci", "bottle-runner"] {
                assert!(!ours.contains(&above.into()), "{}", dir.display());
            }
            seen += 1;
        }
    }
    assert!(seen > 3);
}

#[test]
fn the_engine_has_no_terminal() {
    let engine = Path::new(env!("CARGO_MANIFEST_DIR")).join("engine");
    let manifest = fs::read_to_string(engine.join("Cargo.toml")).unwrap();
    for not in ["clap", "crossterm", "ratatui"] {
        assert!(!manifest.contains(not), "{not}");
    }
    let (mut dirs, mut seen) = (vec![engine.join("src")], 0);
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
                continue;
            }
            let text = fs::read_to_string(&path).unwrap();
            // Its tests may print.
            let code = text.split("#[cfg(test)]\nmod tests").next().unwrap();
            for (n, line) in code.lines().enumerate() {
                let prints = line.contains("print!(") || line.contains("println!(");
                let comment = line.trim_start().starts_with("//");
                assert!(!prints || comment, "{}:{}: {line}", path.display(), n + 1);
            }
            seen += 1;
        }
    }
    assert!(seen > 50, "{seen}");
}

/// The directories of the crate in `dir` and each of ours it's built from, as the workspace has them.
fn built_from(dir: &str) -> Vec<String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let workspace = fs::read_to_string(root.join("Cargo.toml")).unwrap();
    let dir_of = |name: &str| -> String {
        let line = (workspace.lines())
            .find(|l| l.starts_with(&format!("{name} = ")))
            .unwrap_or_else(|| panic!("{name} isn't in the workspace's dependencies"));
        line.split('"').nth(1).unwrap().to_string()
    };
    let mut dirs = vec![dir.to_string()];
    let mut at = 0;
    while at < dirs.len() {
        for name in ours(&root.join(&dirs[at])) {
            let dir = dir_of(&name);
            if !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
        at += 1;
    }
    dirs
}

/// What libexec's `script` hashes to tell whether its program is to be built again.
fn hashed(script: &str) -> Vec<String> {
    let libexec = Path::new(env!("CARGO_MANIFEST_DIR")).join("../libexec");
    let script = fs::read_to_string(libexec.join(script)).unwrap();
    let line = script
        .lines()
        .find(|l| l.contains("sources=$(find"))
        .unwrap();
    line.split_whitespace().map(String::from).collect()
}

/// A change to any crate a program's built from builds it again.
#[test]
fn a_program_is_built_again_when_any_crate_its_built_from_changes() {
    let runner = hashed("bottle-runner-build");
    for dir in built_from("bottle/runner") {
        assert!(runner.contains(&dir), "{dir} isn't in {runner:?}");
    }
    // bottle's directory has other crates in it, so it's by what's its own.
    let bottle = hashed("bottle-build");
    for dir in built_from("bottle") {
        let own = [format!("{dir}/src"), format!("{dir}/Cargo.toml")];
        let has = bottle.contains(&dir) || own.iter().all(|own| bottle.contains(own));
        assert!(has, "{dir} isn't in {bottle:?}");
    }
}
