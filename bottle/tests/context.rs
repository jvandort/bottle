//! What an agent is told: the whole of ~/BOTTLE.md, word for word, as bottle writes it in a bottle.
//! tests/fixtures/ has it for a thread that has some of everything, and for that thread's sidecar, so
//! a change to any of it shows in review as the agent would read it. BOTTLE_WRITE_FIXTURES=1 writes
//! them as they are now.

mod harness;

use std::fs;
use std::path::Path;

use harness::{Bottle, Runner};

/// The ~/BOTTLE.md in `machine`, a stand-in's directory for one, is what the fixture `name` says, with
/// what's this run's own said as if it were always the same.
fn is_as_kept(f: &Bottle, machine: &Path, name: &str) {
    let mut told = fs::read_to_string(machine.join("home/BOTTLE.md")).unwrap();
    // The stand-in has a machine's files, and each disk, in directories of its own, and says their
    // paths there.
    let disks = f.record("fix-it")["disks"].as_array().unwrap().clone();
    for disk in &disks {
        let there = f.cli_state.parent().unwrap().join("disks");
        let there = there.join(disk[0].as_str().unwrap());
        told = told.replace(there.to_str().unwrap(), disk[1].as_str().unwrap());
    }
    told = told
        .replace(machine.to_str().unwrap(), "")
        .replace(&f.key(), "project-1234abcd");
    let kept = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    if std::env::var_os("BOTTLE_WRITE_FIXTURES").is_some() {
        fs::create_dir_all(kept.parent().unwrap()).unwrap();
        fs::write(&kept, &told).unwrap();
    }
    let was = fs::read_to_string(&kept).unwrap_or_default();
    assert!(
        told == was,
        "{name} isn't what an agent is told now. If that's meant, BOTTLE_WRITE_FIXTURES=1 writes it, for \
         git diff to show:\n{told}"
    );
}

/// Runner desktop, and settings with some of everything but another repo.
fn configured(f: &mut Bottle) -> Runner {
    f.set("FAKE_CLI_MEMORY", "131072");
    let desktop = f.add_runner("desktop");
    f.ok(&[
        "configure",
        "--feature",
        "claude",
        "--feature",
        "python",
        "--disk",
        "/data:100G",
        "--disk",
        "/cache:5G",
        "--permission",
        "list-bottles",
        "--permission",
        "message-any",
    ]);
    f.ok(&[
        "sidecar",
        "configure",
        "--runner",
        "desktop",
        "--feature",
        "python",
        "--memory",
        "16G",
    ]);
    desktop
}

#[test]
fn an_agent_is_told_this() {
    let mut f = Bottle::new();
    let desktop = configured(&mut f);
    let tool = f.make_repo("tool");
    f.ok(&["configure", "--git", tool.to_str().unwrap()]);
    f.ok(&["new", "fix-it"]);
    // Its next bottle is made with its sidecar.
    f.ok(&["pause", "fix-it"]);
    f.ok(&["sidecar", "configure", "fix-it", "--runner", "desktop"]);
    f.ok(&["claude", "fix-it"]);
    is_as_kept(&f, &f.there("fix-it"), "BOTTLE.md");
    let sidecar = f.bottle_name("fix-it") + "-sidecar";
    let there = desktop.home.join(".standin/machines").join(sidecar);
    is_as_kept(&f, &there, "BOTTLE-sidecar.md");
}

/// A bottle given its sidecar as it runs is told the same, and one given another repo is still told
/// of its disks.
#[test]
fn an_agent_is_told_the_same_of_what_its_given_as_it_runs() {
    let mut f = Bottle::new();
    configured(&mut f);
    let tool = f.make_repo("tool");
    f.ok(&["configure", "--git", tool.to_str().unwrap()]);
    f.ok(&["new", "fix-it"]);
    f.ok(&["sidecar", "add", "fix-it"]);
    is_as_kept(&f, &f.there("fix-it"), "BOTTLE.md");
    let more = f.make_repo("more");
    f.ok(&["configure", "fix-it", "--git", more.to_str().unwrap()]);
    let told = fs::read_to_string(f.there("fix-it").join("home/BOTTLE.md")).unwrap();
    assert!(told.contains("/workspace/more"), "{told}");
    assert!(told.contains("\n## Disks\n"), "{told}");
}
