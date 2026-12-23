//! bottle-vm's store moved from ~/.bottle to ~/.bottle/vm when bottle, which was bottle, took
//! ~/.bottle for its own. The first bottle-vm to run with the default home moves what it kept
//! there, under a lock, and points each machine's config at the stages' new place. It won't while
//! a machine runs from the old place: a running VM reopens its sockets, its CA and the HTTP cache
//! by their paths. Until then it refuses every command but a VM's own. With $BOTTLE_VM_HOME set it
//! moves nothing, so `BOTTLE_VM_HOME=~/.bottle bottle vm stop NAME` stops one at the old place.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// What bottle-vm kept in ~/.bottle. All of it moves.
const MOVED: [&str; 3] = ["krun", "stages", "cache"];

/// Moves what bottle-vm kept in ~/.bottle to its home, if it hasn't been moved yet.
pub fn relocate() -> Result<(), String> {
    if std::env::var_os("BOTTLE_VM_HOME").is_some() {
        return Ok(());
    }
    let new = crate::home();
    let Some(old) = new.parent().map(Path::to_path_buf) else {
        return Ok(());
    };
    relocate_from(&old, &new)
}

fn relocate_from(old: &Path, new: &Path) -> Result<(), String> {
    if !MOVED.iter().any(|d| old.join(d).exists()) {
        return Ok(());
    }
    let failed = |e: io::Error| {
        format!(
            "moving bottle-vm's store from {} to {}: {e}",
            old.display(),
            new.display()
        )
    };
    fs::create_dir_all(new).map_err(failed)?;
    // Released as it's closed.
    let lock = fs::File::create(new.join(".relocate.lock")).map_err(failed)?;
    lock.lock().map_err(failed)?;
    let running = running(&old.join("krun/machines"));
    if !running.is_empty() {
        return Err(format!(
            "bottle-vm's store moves from {} to {}, which it can't while {} {} running from there. \
             Stop {} with `BOTTLE_VM_HOME={} bottle vm stop NAME` first",
            old.display(),
            new.display(),
            running.join(", "),
            if running.len() == 1 { "is" } else { "are" },
            if running.len() == 1 { "it" } else { "them" },
            old.display(),
        ));
    }
    for dir in MOVED {
        let (from, to) = (old.join(dir), new.join(dir));
        // Another bottle-vm moved it while this one waited for the lock.
        if !from.exists() {
            continue;
        }
        if to.exists() {
            return Err(failed(io::Error::other(format!(
                "both {} and {} exist",
                from.display(),
                to.display()
            ))));
        }
        fs::rename(&from, &to).map_err(failed)?;
    }
    repoint(old, new).map_err(failed)
}

/// The machines in `machines` whose VM runs: its process holds the lock on its pid file.
fn running(machines: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(machines) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|e| fs::File::open(e.path().join("pid")).is_ok_and(|pid| pid.try_lock().is_err()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Each machine's config at `new` names its image's disks by absolute path: those in `old`'s
/// stages are made `new`'s.
fn repoint(old: &Path, new: &Path) -> io::Result<()> {
    let mut olds = vec![old.join("stages")];
    if let Ok(real) = fs::canonicalize(old) {
        olds.push(real.join("stages"));
    }
    let stages = new.join("stages");
    let Ok(entries) = fs::read_dir(new.join("krun/machines")) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let path = entry.path().join("config.json");
        let Ok(text) = fs::read(&path) else {
            continue;
        };
        let mut config: serde_json::Value = serde_json::from_slice(&text)
            .map_err(|e| io::Error::other(format!("{}: {e}", path.display())))?;
        let Some(image) = config["image"].as_array_mut() else {
            continue;
        };
        let mut changed = false;
        for disk in image.iter_mut() {
            let Some(at) = disk.as_str().map(PathBuf::from) else {
                continue;
            };
            if let Some(rest) = olds.iter().find_map(|o| at.strip_prefix(o).ok()) {
                *disk = stages.join(rest).to_string_lossy().into_owned().into();
                changed = true;
            }
        }
        if changed {
            fs::write(&path, serde_json::to_vec_pretty(&config).unwrap())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "bottle-vm-relocate-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::canonicalize(dir).unwrap()
    }

    #[test]
    fn moves_the_store_and_repoints_machines() {
        let old = dir();
        let new = old.join("vm");
        fs::create_dir_all(old.join("stages")).unwrap();
        fs::write(old.join("stages/s.ext4"), "disk").unwrap();
        fs::create_dir_all(old.join("cache/http")).unwrap();
        let machine = old.join("krun/machines/m");
        fs::create_dir_all(&machine).unwrap();
        let elsewhere = "/elsewhere/d.ext4";
        let disk = old.join("stages/s.ext4").display().to_string();
        fs::write(
            machine.join("config.json"),
            serde_json::to_vec(&serde_json::json!({"image": [elsewhere, disk], "cpus": 2}))
                .unwrap(),
        )
        .unwrap();
        // bottle's own, which stays.
        fs::write(old.join("runners.json"), "{}").unwrap();

        relocate_from(&old, &new).unwrap();

        for d in MOVED {
            assert!(!old.join(d).exists(), "{d}");
            assert!(new.join(d).exists(), "{d}");
        }
        assert!(old.join("runners.json").exists());
        assert_eq!(
            fs::read_to_string(new.join("stages/s.ext4")).unwrap(),
            "disk"
        );
        let config: serde_json::Value =
            serde_json::from_slice(&fs::read(new.join("krun/machines/m/config.json")).unwrap())
                .unwrap();
        let moved = new.join("stages/s.ext4").display().to_string();
        assert_eq!(config["image"], serde_json::json!([elsewhere, moved]));
        assert_eq!(config["cpus"], 2);
        // Once moved, nothing more to do.
        relocate_from(&old, &new).unwrap();
        fs::remove_dir_all(old).unwrap();
    }

    #[test]
    fn a_running_machine_keeps_it_where_it_is() {
        let old = dir();
        let new = old.join("vm");
        let machine = old.join("krun/machines/m");
        fs::create_dir_all(&machine).unwrap();
        let pid = fs::File::create(machine.join("pid")).unwrap();
        pid.lock().unwrap();

        let refused = relocate_from(&old, &new).unwrap_err();
        assert!(refused.contains("while m is running"), "{refused}");
        assert!(refused.contains(&format!(
            "BOTTLE_VM_HOME={} bottle vm stop NAME",
            old.display()
        )));
        assert!(old.join("krun/machines/m").exists());

        // Not only closed: a process another test is starting may have it open until it execs.
        pid.unlock().unwrap();
        relocate_from(&old, &new).unwrap();
        assert!(new.join("krun/machines/m").exists());
        fs::remove_dir_all(old).unwrap();
    }
}
