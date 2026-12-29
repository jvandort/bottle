//! What's in which crate, by what each depends on:
//!
//! - bottle runs machines, and builds their images, by running bottle-runner, never by linking it: it
//!   depends on nothing of it but bottle-formats, the types of what they say to each other.
//! - bottle-runner has bottle-vm (and its agent's client), bottle-disk, bottle-build, and bottle-oci, and nothing of bottle's own.
//! - bottle-build makes disks with bottle-vm's machines. bottle-oci knows registries alone.
//! - bottle-vm, and the rest of vm/, knows machines and disks, and not what they're for: none of it
//!   depends on builds, registries, or bottle-runner.
//! - In bottle, what does an operation knows nothing of what asked for it: not the CLI, nor bottle
//!   serve, nor the terminal. It tells its Task's watcher how it goes (src/task.rs).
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
    assert_eq!(ours(bottle), ["bottle-formats"]);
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

/// What asks for operations: the rest of src/ is what does them. sizes.rs is only tests.
const ASKS: [&str; 5] = ["cli", "serve", "hook.rs", "main.rs", "sizes.rs"];

#[test]
fn what_does_an_operation_neither_prints_nor_knows_what_asked() {
    let mut dirs = vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("src")];
    let top = dirs[0].clone();
    let mut seen = 0;
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if dir == top && ASKS.iter().any(|a| path.ends_with(a)) {
                continue;
            }
            if path.is_dir() {
                dirs.push(path);
                continue;
            }
            for (n, line) in fs::read_to_string(&path).unwrap().lines().enumerate() {
                if line.trim_start().starts_with("//") {
                    continue;
                }
                for not in [
                    "print!(",
                    "println!(",
                    "crate::cli",
                    "crate::serve",
                    "crate::hook",
                ] {
                    assert!(!line.contains(not), "{}:{}: {line}", path.display(), n + 1);
                }
            }
            seen += 1;
        }
    }
    assert!(seen > 50, "{seen}");
}

/// What libexec/bottle-runner-build hashes to tell whether bottle-runner is to be built again: each
/// crate it's built from, so a change to any of them builds it.
#[test]
fn bottle_runner_is_built_again_when_any_crate_its_built_from_changes() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let script = fs::read_to_string(root.join("libexec/bottle-runner-build")).unwrap();
    let line = script
        .lines()
        .find(|l| l.contains("sources=$(find"))
        .unwrap();
    let hashed: Vec<&str> = line.split_whitespace().collect();
    // Each of ours, by its directory, as the workspace has them.
    let workspace = fs::read_to_string(root.join("Cargo.toml")).unwrap();
    let dir_of = |name: &str| -> String {
        let line = (workspace.lines())
            .find(|l| l.starts_with(&format!("{name} = ")))
            .unwrap_or_else(|| panic!("{name} isn't in the workspace's dependencies"));
        line.split('"').nth(1).unwrap().to_string()
    };
    let mut dirs = vec!["bottle/runner".to_string()];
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
    for dir in &dirs {
        assert!(hashed.contains(&dir.as_str()), "{dir} isn't in {line}");
    }
}
