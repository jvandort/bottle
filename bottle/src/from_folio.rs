//! bottle was called folio, and kept its home in ~/.folio. The first bottle to run with the default
//! home moves that home's contents into ~/.bottle, beside bottle-vm's store (~/.bottle/vm, which
//! bottle-vm moves itself), and puts right what named the old home or the old name outside it:
//!
//! - **Repos named by a path in the home**: the broker's identity is `<home>/repos/broker`, and a
//!   repo's directory is keyed by its path. Its record names the new home, and its directory is
//!   renamed for that path's key.
//! - **The hooks** in hooks/ run the program that wrote them, by its path, which was folio's.
//!   They're written again, to run this one.
//! - **Lane remotes**, in your repos and in the notes repos in the home, run git's receive-pack with
//!   core.hooksPath in the home and the lane in `folio.remote` and `folio.out`. They're rewritten
//!   with the new home and `bottle.remote` and `bottle.out`.
//! - **Obsidian's list of vaults** names the notes vaults in the home by their paths. Those under
//!   the old home are made the new one's, keeping their IDs.
//! - **The Keychain**: each credential a feature declares is copied from the service "folio" to
//!   "bottle". The old items stay.
//!
//! It moves nothing while something could be using the old home: folio serve, a machine bottle-vm
//! has (a thread's bottle mounts directories there; pause every thread first), or Obsidian, which
//! may write its list of vaults over while it runs. Each step is safe to run again, and ~/.folio is
//! removed last, so one cut short is finished by the next run.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::task::Task;

/// Where folio kept its home.
const OLD: &str = ".folio";
/// The Keychain service folio kept credentials under.
const OLD_SERVICE: &str = "folio";

/// Moves folio's home into bottle's, if there's one to move and bottle's home is the default.
pub fn ensure(task: &Task) -> Result<(), String> {
    if std::env::var_os("BOTTLE_HOME").is_some() {
        return Ok(());
    }
    let old = PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(OLD);
    let is_dir = fs::symlink_metadata(&old).is_ok_and(|m| m.is_dir());
    if !is_dir {
        return Ok(());
    }
    let new = crate::home();
    blocked(task, &old)?;
    let lock = lock(&new)?;
    // Another bottle may have finished it while this one waited.
    if !old.exists() {
        return Ok(());
    }
    crate::task::say!(
        task,
        "home",
        "bottle: moving folio's home, {}, to {}",
        old.display(),
        new.display()
    );
    move_home(&old, &new)?;
    rekey_owned(&old, &new)?;
    rewrite_hooks(&new.join("hooks"))?;
    let mut repos: Vec<PathBuf> = crate::repos::known().into_iter().map(|r| r.path).collect();
    repos.extend(repos_in(&new, 4));
    for repo in &repos {
        if repo.exists() {
            rewrite_lanes(repo, &old, &new)?;
        }
    }
    crate::obsidian::rehome(&old, &new)?;
    crate::auth::copy_service(OLD_SERVICE)?;
    fs::remove_dir(&old).map_err(|e| format!("{}: {e}", old.display()))?;
    drop(lock);
    Ok(())
}

/// Why folio's home can't move now, if something may be using it.
fn blocked(task: &Task, old: &Path) -> Result<(), String> {
    if std::os::unix::net::UnixStream::connect(old.join("serve.sock")).is_ok() {
        return Err(format!(
            "folio's home, {}, moves to bottle's, which it can't while folio serve runs. Stop it with \
             the folio that started it (`folio serve stop`), then run bottle again",
            old.display()
        ));
    }
    let machines =
        crate::machines::states(&crate::machines::Cli::on(crate::machines::LOCAL, task))?;
    if !machines.is_empty() {
        let names: Vec<&str> = machines.keys().map(String::as_str).collect();
        return Err(format!(
            "folio's home, {}, moves to bottle's, which it can't while bottle-vm has machines that may \
             use it: {}. Pause every thread with the folio that made them first, or delete the \
             machines with `bottle vm delete NAME`",
            old.display(),
            names.join(", ")
        ));
    }
    if crate::obsidian::running() {
        return Err(format!(
            "folio's home, {}, moves to bottle's, which it can't while Obsidian runs: it may write its \
             list of vaults over. Quit Obsidian, then run bottle again",
            old.display()
        ));
    }
    Ok(())
}

/// The lock for moving into `new`, held while it's kept.
fn lock(new: &Path) -> Result<fs::File, String> {
    let failed = |e: io::Error| format!("{}: {e}", new.display());
    crate::store::private_dir(new).map_err(failed)?;
    let lock = fs::File::create(new.join(".from-folio.lock")).map_err(failed)?;
    lock.lock().map_err(failed)?;
    Ok(lock)
}

/// Directories both homes may have that are merged, file by file: logs, and ssh's.
const MERGED: [&str; 2] = ["logs", "ssh"];
/// What the Python bottle kept in ~/.bottle, before folio, of which these say it's there.
const PYTHON_ERA: [&str; 3] = ["bottled.sock", "repos.json", "images"];

/// Everything in `old` moved into `new`, but Finder's .DS_Store. A directory both have is merged
/// if it's one of MERGED; any other name both have is a clash, and every clash is found before
/// anything moves, so a refusal leaves both homes as they were.
fn move_home(old: &Path, new: &Path) -> Result<(), String> {
    let mut clashes = Vec::new();
    plan(old, new, &mut clashes)?;
    if !clashes.is_empty() {
        let listed: Vec<String> = clashes
            .iter()
            .map(|c| format!("  {}", c.display()))
            .collect();
        let python = PYTHON_ERA.iter().any(|n| new.join(n).exists());
        return Err(format!(
            "folio's home, {}, can't be moved into {}, which has these already:\n{}\n{}Move \
             them aside or delete them, then run bottle again",
            old.display(),
            new.display(),
            listed.join("\n"),
            if python {
                format!(
                    "{} looks like the Python bottle's home, from before folio: what it kept \
                     there is no longer used. ",
                    new.display()
                )
            } else {
                String::new()
            }
        ));
    }
    merge(old, new)
}

/// The names under `old` that `new` has too, and can't be merged.
fn plan(old: &Path, new: &Path, clashes: &mut Vec<PathBuf>) -> Result<(), String> {
    for entry in fs::read_dir(old).map_err(|e| format!("{}: {e}", old.display()))? {
        let entry = entry.map_err(|e| format!("{}: {e}", old.display()))?;
        let name = entry.file_name();
        let to = new.join(&name);
        if name == ".DS_Store" || fs::symlink_metadata(&to).is_err() {
            continue;
        }
        let both_dirs = to.is_dir() && entry.file_type().is_ok_and(|t| t.is_dir());
        if both_dirs && MERGED.iter().any(|m| name == *m) {
            plan(&entry.path(), &to, clashes)?;
        } else {
            clashes.push(to);
        }
    }
    Ok(())
}

/// `old` moved into `new`, which plan found no clash in.
fn merge(old: &Path, new: &Path) -> Result<(), String> {
    let failed = |p: &Path, e: io::Error| format!("{}: {e}", p.display());
    for entry in fs::read_dir(old).map_err(|e| failed(old, e))? {
        let entry = entry.map_err(|e| failed(old, e))?;
        let (from, to) = (entry.path(), new.join(entry.file_name()));
        if entry.file_name() == ".DS_Store" {
            fs::remove_file(&from).map_err(|e| failed(&from, e))?;
        } else if fs::symlink_metadata(&to).is_ok() {
            merge(&from, &to)?;
            fs::remove_dir(&from).map_err(|e| failed(&from, e))?;
        } else {
            fs::rename(&from, &to).map_err(|e| failed(&from, e))?;
        }
    }
    Ok(())
}

/// Each repo in `new` that folio named by a path in its own home (the broker's identity, say)
/// named by that path in `new` instead, its record saying so and its directory renamed for the
/// key that path gives. One whose directory's already renamed only has its record rewritten.
fn rekey_owned(old: &Path, new: &Path) -> Result<(), String> {
    let failed = |p: &Path, e: io::Error| format!("{}: {e}", p.display());
    for entry in fs::read_dir(new).map_err(|e| failed(new, e))? {
        let dir = entry.map_err(|e| failed(new, e))?.path();
        let record = dir.join("repo.json");
        let Some(mut data) = crate::store::read_json(&record)? else {
            continue;
        };
        let (Some(name), Some(path)) = (
            data.get("name").and_then(|v| v.as_str()),
            data.get("path").and_then(|v| v.as_str()),
        ) else {
            continue;
        };
        let Ok(rest) = Path::new(path).strip_prefix(old) else {
            continue;
        };
        let path = new.join(rest);
        let to = new.join(crate::repos::Repo::new(name, &path).key());
        if to != dir {
            if fs::symlink_metadata(&to).is_ok() {
                return Err(format!(
                    "{} is {name}'s, named by {}, but {} is there already: move or delete one, \
                     then run bottle again",
                    dir.display(),
                    path.display(),
                    to.display()
                ));
            }
            fs::rename(&dir, &to).map_err(|e| failed(&dir, e))?;
        }
        data["path"] = path.to_string_lossy().into_owned().into();
        crate::store::write_json(&to.join("repo.json"), &data)?;
    }
    Ok(())
}

/// Each hook script under `dir` written again, to run this program.
fn rewrite_hooks(dir: &Path) -> Result<(), String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            rewrite_hooks(&path)?;
            continue;
        }
        let Ok(script) = fs::read_to_string(&path) else {
            continue;
        };
        let Some(command) = script.lines().find_map(|l| {
            l.strip_prefix("exec '")?
                .split_once("' hook ")
                .map(|(_, c)| c)
        }) else {
            continue;
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        crate::git_hooks::write(dir, &[(&name, command)])
            .map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(())
}

/// The git repos at most `depth` directories below `dir`, not following links, and not inside
/// bottle-vm's store or the mirrors.
fn repos_in(dir: &Path, depth: usize) -> Vec<PathBuf> {
    let mut found = Vec::new();
    if dir.join(".git").exists() {
        found.push(dir.to_path_buf());
        return found;
    }
    if depth == 0 {
        return found;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return found;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if entry.file_type().is_ok_and(|t| t.is_dir()) && name != "vm" && name != "git" {
            found.extend(repos_in(&entry.path(), depth - 1));
        }
    }
    found
}

/// The lane remotes of the repo at `repo` made to name `new`'s hooks and bottle's config.
fn rewrite_lanes(repo: &Path, old: &Path, new: &Path) -> Result<(), String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "config",
            "--local",
            "-z",
            "--get-regexp",
            r"^remote\..*\.receivepack$",
        ])
        .output()
        .map_err(|e| format!("git: {e}"))?;
    // 1: none.
    if !out.status.success() {
        return Ok(());
    }
    let listed = String::from_utf8_lossy(&out.stdout).into_owned();
    for item in listed.split('\0').filter(|i| !i.is_empty()) {
        let Some((key, value)) = item.split_once('\n') else {
            continue;
        };
        let rewritten = rehomed(value, old, new);
        if rewritten == value {
            continue;
        }
        let status = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["config", "--local", "--replace-all", key, &rewritten])
            .status()
            .map_err(|e| format!("git: {e}"))?;
        if !status.success() {
            return Err(format!("{}: couldn't set {key}", repo.display()));
        }
    }
    Ok(())
}

/// A lane remote's receive-pack command, made to name `new` where it named `old`, and bottle's
/// config where it named folio's.
fn rehomed(command: &str, old: &Path, new: &Path) -> String {
    command
        .replace(&old.display().to_string(), &new.display().to_string())
        .replace("-c folio.remote=", "-c bottle.remote=")
        .replace("-c folio.out=", "-c bottle.out=")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tempdir;

    fn git(repo: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[test]
    fn a_lane_remote_is_rehomed_and_another_left_alone() {
        let _env = tempdir::isolated();
        let tmp = tempdir::Dir::new();
        let (old, new, repo) = (
            tmp.path().join(".folio"),
            tmp.path().join(".bottle"),
            tmp.path().join("repo"),
        );
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        let lane = format!(
            "git -c core.hooksPath={}/hooks/lane -c folio.remote=bottle/t -c folio.out=t-out \
             -c receive.denyCurrentBranch=ignore --namespace=t-in receive-pack",
            old.display()
        );
        git(&repo, &["config", "remote.bottle/t.receivepack", &lane]);
        git(
            &repo,
            &["config", "remote.origin.receivepack", "git receive-pack"],
        );

        rewrite_lanes(&repo, &old, &new).unwrap();

        assert_eq!(
            git(&repo, &["config", "remote.bottle/t.receivepack"]),
            format!(
                "git -c core.hooksPath={}/hooks/lane -c bottle.remote=bottle/t -c bottle.out=t-out \
                 -c receive.denyCurrentBranch=ignore --namespace=t-in receive-pack",
                new.display()
            )
        );
        assert_eq!(
            git(&repo, &["config", "remote.origin.receivepack"]),
            "git receive-pack"
        );
    }

    #[test]
    fn a_repo_named_in_the_old_home_is_named_in_the_new_one_and_its_directory_renamed() {
        use crate::repos::Repo;
        let tmp = tempdir::Dir::new();
        let (old, new) = (tmp.path().join(".folio"), tmp.path().join(".bottle"));
        let folios = Repo::new("broker", old.join("repos/broker"));
        let bottles = Repo::new("broker", new.join("repos/broker"));
        let yours = Repo::new("stax", "/somewhere/stax");
        let record = |repo: &Repo, dir: &Path| {
            fs::create_dir_all(dir.join("broker/notes")).unwrap();
            let data = serde_json::json!({"name": repo.name, "path": repo.path, "runner": "local"});
            crate::store::write_json(&dir.join("repo.json"), &data).unwrap();
        };
        record(&folios, &new.join(folios.key()));
        record(&yours, &new.join(yours.key()));

        rekey_owned(&old, &new).unwrap();

        assert!(!new.join(folios.key()).exists());
        assert!(new.join(bottles.key()).join("broker/notes").is_dir());
        let data = crate::store::read_json(&new.join(bottles.key()).join("repo.json"))
            .unwrap()
            .unwrap();
        assert_eq!(data["path"], bottles.path.to_str().unwrap());
        assert_eq!(data["runner"], "local");
        let stax = crate::store::read_json(&new.join(yours.key()).join("repo.json"))
            .unwrap()
            .unwrap();
        assert_eq!(stax["path"], "/somewhere/stax");

        // Cut short after the rename, before the record: the next run rewrites it.
        record(&folios, &new.join(bottles.key()));
        rekey_owned(&old, &new).unwrap();
        let data = crate::store::read_json(&new.join(bottles.key()).join("repo.json"))
            .unwrap()
            .unwrap();
        assert_eq!(data["path"], bottles.path.to_str().unwrap());

        // Both there: refused, nothing moved.
        record(&folios, &new.join(folios.key()));
        assert!(
            rekey_owned(&old, &new)
                .unwrap_err()
                .contains("is there already")
        );
        assert!(new.join(folios.key()).exists());
    }

    #[test]
    fn the_home_is_merged_in_and_a_clash_refused() {
        let tmp = tempdir::Dir::new();
        let (old, new) = (tmp.path().join(".folio"), tmp.path().join(".bottle"));
        fs::create_dir_all(old.join("logs")).unwrap();
        fs::write(old.join("logs/folio.log"), "old").unwrap();
        fs::write(old.join("runners.json"), "{}").unwrap();
        fs::create_dir_all(old.join("r-1/notes/.git")).unwrap();
        // What bottle-vm and this run's log put there first.
        fs::create_dir_all(new.join("vm/stages")).unwrap();
        fs::create_dir_all(new.join("logs")).unwrap();
        fs::write(new.join("logs/bottle.log"), "new").unwrap();

        move_home(&old, &new).unwrap();

        assert_eq!(fs::read_dir(&old).unwrap().count(), 0);
        assert_eq!(
            fs::read_to_string(new.join("logs/folio.log")).unwrap(),
            "old"
        );
        assert_eq!(
            fs::read_to_string(new.join("logs/bottle.log")).unwrap(),
            "new"
        );
        assert!(new.join("runners.json").exists());
        assert!(new.join("vm/stages").exists());
        assert_eq!(repos_in(&new, 4), [new.join("r-1/notes")]);

        fs::write(old.join("runners.json"), "{}").unwrap();
        let refused = move_home(&old, &new).unwrap_err();
        assert!(
            refused.contains(&new.join("runners.json").display().to_string()),
            "{refused}"
        );
    }

    /// A ~/.bottle the Python bottle left, before folio: every clash is named at once, nothing
    /// moves, and a directory both have isn't merged unless it's a log's.
    #[test]
    fn a_python_era_home_is_refused_whole_before_anything_moves() {
        let tmp = tempdir::Dir::new();
        let (old, new) = (tmp.path().join(".folio"), tmp.path().join(".bottle"));
        for home in [&old, &new] {
            fs::create_dir_all(home.join("views/abc.git/objects")).unwrap();
            fs::write(home.join("views/abc.git/HEAD"), "ref").unwrap();
            fs::write(home.join("runners.json"), "{}").unwrap();
            fs::write(home.join(".DS_Store"), "").unwrap();
            fs::create_dir_all(home.join("logs")).unwrap();
        }
        fs::write(old.join("logs/serve.log"), "").unwrap();
        fs::write(old.join("messages.key"), "k").unwrap();
        fs::write(new.join("repos.json"), "{}").unwrap();

        let refused = move_home(&old, &new).unwrap_err();
        for clash in ["runners.json", "views"] {
            assert!(
                refused.contains(&new.join(clash).display().to_string()),
                "{refused}"
            );
        }
        assert!(!refused.contains(".DS_Store"), "{refused}");
        assert!(refused.contains("the Python bottle's home"), "{refused}");
        assert!(old.join("messages.key").exists() && old.join("logs/serve.log").exists());

        for aside in ["runners.json", "views", "repos.json"] {
            let p = new.join(aside);
            if p.is_dir() {
                fs::remove_dir_all(p).unwrap();
            } else {
                fs::remove_file(p).unwrap();
            }
        }
        move_home(&old, &new).unwrap();
        assert_eq!(fs::read_dir(&old).unwrap().count(), 0);
        assert!(new.join("messages.key").exists() && new.join("logs/serve.log").exists());
        assert!(new.join("views/abc.git/HEAD").exists());
    }

    #[test]
    fn obsidians_vaults_in_the_old_home_are_the_new_ones() {
        let env = tempdir::isolated();
        let tmp = tempdir::Dir::new();
        let config = tmp.path().join("obsidian.json");
        tempdir::set(&env, "BOTTLE_OBSIDIAN_CONFIG", config.to_str().unwrap());
        let (old, new) = (tmp.path().join(".folio"), tmp.path().join(".bottle"));
        let vaults = serde_json::json!({"vaults": {
            "aaaa": {"path": old.join("r-1/t/notes").display().to_string(), "ts": 1, "open": true},
            "bbbb": {"path": "/elsewhere/vault", "ts": 2},
        }, "other": "kept"});
        fs::write(&config, vaults.to_string()).unwrap();

        crate::obsidian::rehome(&old, &new).unwrap();

        let after: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&config).unwrap()).unwrap();
        assert_eq!(
            after["vaults"]["aaaa"],
            serde_json::json!({"path": new.join("r-1/t/notes").display().to_string(), "ts": 1, "open": true})
        );
        assert_eq!(after["vaults"]["bbbb"]["path"], "/elsewhere/vault");
        assert_eq!(after["other"], "kept");
    }

    #[test]
    fn hooks_are_written_again_to_run_this_program() {
        let _env = tempdir::isolated();
        let tmp = tempdir::Dir::new();
        let lane = tmp.path().join("hooks/lane");
        fs::create_dir_all(&lane).unwrap();
        fs::write(
            lane.join("pre-receive"),
            "#!/bin/sh\n# folio's (serve/hook.rs).\nexec '/old/folio' hook lane-pre-receive\n",
        )
        .unwrap();
        fs::write(lane.join("notes.txt"), "not a hook\n").unwrap();

        rewrite_hooks(&tmp.path().join("hooks")).unwrap();

        let script = fs::read_to_string(lane.join("pre-receive")).unwrap();
        assert!(!script.contains("/old/folio"), "{script}");
        assert!(script.ends_with(" hook lane-pre-receive\n"), "{script}");
        assert_eq!(
            fs::read_to_string(lane.join("notes.txt")).unwrap(),
            "not a hook\n"
        );
    }
}
