//! bottle-vm's store moved from ~/.bottle to ~/.bottle/vm when bottle, which was bottle, took
//! ~/.bottle for its own. The first bottle-vm to run with the default home moves what it kept
//! there, under a lock, and points each machine's config at the stages' new place. It won't while
//! a machine runs from the old place: a running VM reopens its sockets, its CA and the HTTP cache
//! by their paths. Until then it refuses every command but a VM's own. With $BOTTLE_VM_HOME set it
//! moves nothing, so `BOTTLE_VM_HOME=~/.bottle bottle vm stop NAME` stops one at the old place.
//!
//! Disks were kept in two places before they were one thing: layers in stages/, and each machine's
//! root in its directory, krun/machines/NAME/disk.ext4. The first
//! bottle-vm to find any of them there moves them all to disks/ (see bottle-disk's store.rs), under the same lock,
//! wherever its home is, and points each machine's config at its layers' new place. A running
//! machine's disks move too: its VM has them open, and goes on with them where they are.
//!
//! A machine's config named the layers it was on by path, bottom first (`image`), and its root was
//! implicit, made at its first start (`storage_gib`). Now each disk names its parent, and a machine
//! names every disk it mounts, its root at / (`disks`). Each such config is rewritten: each layer is
//! made the parent of the one above it, if it has none yet, the top one the root's, and the root
//! made, empty, if it never was. Once that's done, it's never looked for again (`.disks-gathered`).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// What bottle-vm kept in ~/.bottle. All of it moves.
const MOVED: [&str; 3] = ["krun", "stages", "cache"];

/// Moves what bottle-vm kept in ~/.bottle to its home, if it hasn't been moved yet.
pub fn relocate() -> Result<(), String> {
    let new = crate::home();
    if std::env::var_os("BOTTLE_VM_HOME").is_none()
        && let Some(old) = new.parent().map(Path::to_path_buf)
    {
        relocate_from(&old, &new)?;
    }
    // Once both are done, nothing's left for either: what's made since is made as it is now.
    let done = new.join(".disks-gathered");
    if done.exists() {
        return Ok(());
    }
    gather_disks(&new)?;
    name_disks(&new)?;
    fs::create_dir_all(&new)
        .and_then(|()| fs::write(&done, ""))
        .map_err(|e| format!("{}: {e}", done.display()))
}

/// Rewrites each machine config in `home` that names its layers by path, as the module says.
fn name_disks(home: &Path) -> Result<(), String> {
    let machines = home.join("krun/machines");
    let old = |path: &Path| {
        fs::read(path.join("config.json"))
            .ok()
            .and_then(|t| serde_json::from_slice::<serde_json::Value>(&t).ok())
            .is_some_and(|c| c.get("image").is_some())
    };
    let Ok(entries) = fs::read_dir(&machines) else {
        return Ok(());
    };
    let mut todo: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| old(p))
        .collect();
    if todo.is_empty() {
        return Ok(());
    }
    todo.sort();
    let failed = |e: io::Error| format!("naming machines' disks in {}: {e}", home.display());
    // Released as it's closed.
    let lock = fs::File::create(home.join(".relocate.lock")).map_err(failed)?;
    lock.lock().map_err(failed)?;
    let store = bottle_disk::store::Store::new(home.join("disks"));
    let store = store.lock().map_err(failed)?;
    for machine in todo.into_iter().filter(|p| old(p)) {
        name_disks_of(&store, &machine).map_err(failed)?;
    }
    Ok(())
}

fn name_disks_of(store: &bottle_disk::store::Locked, machine: &Path) -> io::Result<()> {
    let path = machine.join("config.json");
    let mut config: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
    let name = machine
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let object = config
        .as_object_mut()
        .ok_or_else(|| io::Error::other(format!("{}: not an object", path.display())))?;
    // Those in the store, by name: one elsewhere, by its path, can't be anyone's parent.
    let dir = fs::canonicalize(&store.dir).unwrap_or(store.dir.clone());
    let layers: Vec<String> = (object.remove("image").into_iter())
        .flat_map(|i| serde_json::from_value::<Vec<PathBuf>>(i).unwrap_or_default())
        .filter(|p| p.parent().and_then(|d| fs::canonicalize(d).ok()).as_ref() == Some(&dir))
        .filter_map(|p| Some(p.file_stem()?.to_string_lossy().into_owned()))
        .filter(|n| store.exists(n))
        .collect();
    let gib = object
        .remove("storage_gib")
        .and_then(|g| g.as_u64())
        .unwrap_or(64);
    for pair in layers.windows(2) {
        let mut meta = store.meta(&pair[1])?;
        if meta.parent.is_none() {
            meta.parent = Some(pair[0].clone());
            store.set_meta(&pair[1], &meta)?;
        }
    }
    if !store.exists(&name) {
        fs::create_dir_all(&store.dir)?;
        bottle_disk::mke2fs::empty(
            &bottle_disk::mke2fs::program()?,
            &store.path(&name)?,
            gib << 30,
        )?;
    }
    let mut meta = store.meta(&name)?;
    meta.parent = layers.last().cloned();
    store.set_meta(&name, &meta)?;
    let mut disks = serde_json::Map::new();
    disks.insert("/".into(), name.into());
    object.insert("disks".into(), disks.into());
    let staged = machine.join(".config.json.relocating");
    fs::write(&staged, serde_json::to_vec_pretty(&config)?)?;
    fs::rename(staged, path)
}

/// Where disks were kept before they were all in disks/: layers.
const SCATTERED: [&str; 1] = ["stages"];

/// Machines' roots in `home`, where each was before it was a disk.
fn roots(home: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = fs::read_dir(home.join("krun/machines")) else {
        return Vec::new();
    };
    let mut roots: Vec<(String, PathBuf)> = entries
        .flatten()
        .map(|e| {
            (
                e.file_name().to_string_lossy().into_owned(),
                e.path().join("disk.ext4"),
            )
        })
        .filter(|(_, root)| root.exists())
        .collect();
    roots.sort();
    roots
}

/// Moves the disks kept in `home` before they were one thing to disks/, if any are left.
fn gather_disks(home: &Path) -> Result<(), String> {
    if !SCATTERED.iter().any(|d| home.join(d).exists()) && roots(home).is_empty() {
        return Ok(());
    }
    let disks = home.join("disks");
    let failed = |e: io::Error| format!("moving bottle-vm's disks to {}: {e}", disks.display());
    fs::create_dir_all(&disks).map_err(failed)?;
    // Released as it's closed.
    let lock = fs::File::create(home.join(".relocate.lock")).map_err(failed)?;
    lock.lock().map_err(failed)?;
    let mut moves = Vec::new();
    for dir in SCATTERED {
        let Ok(entries) = fs::read_dir(home.join(dir)) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            // Half made, half received, or half kept: nobody's.
            if name.to_string_lossy().starts_with('.') {
                continue;
            }
            // A layer's note first: a layer is there once it has both.
            let note = name.to_string_lossy().ends_with(".json");
            moves.push((!note, entry.path(), disks.join(&name)));
        }
    }
    moves.sort();
    for (name, root) in roots(home) {
        moves.push((true, root, disks.join(format!("{name}.ext4"))));
    }
    for (_, from, to) in &moves {
        if to.exists() {
            return Err(failed(io::Error::other(format!(
                "both {} and {} exist",
                from.display(),
                to.display()
            ))));
        }
        fs::rename(from, to).map_err(failed)?;
    }
    let mut olds = vec![home.join("stages")];
    if let Ok(real) = fs::canonicalize(home) {
        olds.push(real.join("stages"));
    }
    repoint_to(home, &olds, &disks).map_err(failed)?;
    for dir in SCATTERED {
        // What's left is nobody's.
        let _ = fs::remove_dir_all(home.join(dir));
    }
    Ok(())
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
    repoint_to(new, &olds, &new.join("stages"))
}

/// Each machine's config in `home` names the layers it's on by absolute path: those in a directory
/// of `olds` are made `to`'s.
fn repoint_to(home: &Path, olds: &[PathBuf], to: &Path) -> io::Result<()> {
    let Ok(entries) = fs::read_dir(home.join("krun/machines")) else {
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
                *disk = to.join(rest).to_string_lossy().into_owned().into();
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
    fn layers_and_roots_become_disks_and_machines_are_repointed() {
        let home = dir();
        fs::create_dir_all(home.join("stages")).unwrap();
        fs::write(home.join("stages/s.ext4"), "layer").unwrap();
        fs::write(home.join("stages/s.json"), "{}").unwrap();
        fs::write(home.join("stages/.t.ext4.1"), "half").unwrap();
        let machine = home.join("krun/machines/m");
        fs::create_dir_all(&machine).unwrap();
        fs::write(machine.join("disk.ext4"), "root").unwrap();
        let layer = home.join("stages/s.ext4").display().to_string();
        fs::write(
            machine.join("config.json"),
            serde_json::to_vec(&serde_json::json!({"image": [layer]})).unwrap(),
        )
        .unwrap();

        gather_disks(&home).unwrap();

        let disks = home.join("disks");
        for (name, was) in [("s.ext4", "layer"), ("s.json", "{}"), ("m.ext4", "root")] {
            assert_eq!(fs::read_to_string(disks.join(name)).unwrap(), was, "{name}");
        }
        assert!(!home.join("stages").exists());
        assert!(!machine.join("disk.ext4").exists());
        let config: serde_json::Value =
            serde_json::from_slice(&fs::read(machine.join("config.json")).unwrap()).unwrap();
        let moved = disks.join("s.ext4").display().to_string();
        assert_eq!(config["image"], serde_json::json!([moved]));
        // Once moved, nothing more to do.
        gather_disks(&home).unwrap();
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn a_machine_on_layers_by_path_names_its_disks_and_its_layers_their_parents() {
        let home = dir();
        let disks = home.join("disks");
        fs::create_dir_all(&disks).unwrap();
        for d in ["a", "b", "m"] {
            fs::write(disks.join(format!("{d}.ext4")), d).unwrap();
        }
        fs::write(disks.join("b.json"), r#"{"labels": {"k": "v"}, "made": 5}"#).unwrap();
        let machine = home.join("krun/machines/m");
        fs::create_dir_all(&machine).unwrap();
        let path = |d: &str| disks.join(format!("{d}.ext4")).display().to_string();
        let old = serde_json::json!({"image": ["/elsewhere/x.ext4", path("a"), path("b")],
            "storage_gib": 8, "cpus": 2});
        fs::write(machine.join("config.json"), old.to_string()).unwrap();

        name_disks(&home).unwrap();

        let config: serde_json::Value =
            serde_json::from_slice(&fs::read(machine.join("config.json")).unwrap()).unwrap();
        assert_eq!(config, serde_json::json!({"cpus": 2, "disks": {"/": "m"}}));
        let store = bottle_disk::store::Store::new(&disks);
        assert_eq!(store.chain("m").unwrap(), ["m", "b", "a"]);
        assert_eq!(store.meta("b").unwrap().labels["k"], "v");
        assert_eq!(store.meta("b").unwrap().created, 5);
        // Once named, nothing more to do.
        name_disks(&home).unwrap();
        fs::remove_dir_all(home).unwrap();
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
