//! Stages made by running things on the stages below: a VM is booted on them with a fresh, empty
//! disk on top, the steps are run in it through the agent, and when it stops, that disk, overlayfs's
//! upper directory, all that changed, is the new stage. Importing an OCI image is the same, its
//! layers applied, in order, on nothing.
//!
//! Stages live in a store, a directory: each `<name>.ext4`, and `<name>.json`, what's below it and
//! how its image runs ([`Stage`]). A stage is named for what made it, so a build of the same, on the
//! same, is the stage there already.
//!
//! A stage can be updated too: what's run then runs on a copy of its disk, on the stages it's on,
//! and the copy is the new stage. The stages below don't grow in number, and the old one is as it
//! was, for the machines on it.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::thread;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::oci::{Image, Layer};
use crate::other;

/// What the names of stages made here are made of, after their inputs: a stage made differently
/// gets a new name.
const FORMAT: &str = "bottle-stage 1";

/// How big a stage's disk is, at most: sparse, what isn't used of it takes no room.
const DISK_BYTES: u64 = 64 << 30;

pub use bottle_formats::recipe::{Mount, Recipe, Step};

/// A stage in the store, as its `.json` has it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stage {
    /// The stages below it, bottom first, by name.
    pub lowers: Vec<String>,
    /// The image's environment, this stage's and those below's.
    pub env: BTreeMap<String, String>,
    pub entrypoint: Option<Vec<String>>,
    pub cmd: Option<Vec<String>>,
    pub labels: BTreeMap<String, String>,
}

/// What a build runs in its VM: `argv`, as root, with `env`, in `cwd`.
pub struct Run {
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: String,
}

/// A VM booted for a build, ready to run what it's given: what a build needs of it.
pub trait Vm {
    /// Runs `run` to its end, `stdin` its input, its output what the build shows as it goes. An
    /// error unless it exits 0, saying how it ended.
    fn run(&self, run: Run, stdin: Box<dyn Read + Send>) -> io::Result<()>;
    /// Runs `run` to its end, with no input: what it said on its stdout. An error as `run`'s.
    fn output(&self, run: Run) -> io::Result<Vec<u8>>;
    /// Has the VM stop: what it wrote made clean on its disks.
    fn stop(&self) -> io::Result<()>;
    /// Waits for the VM to end, once it's been told to stop.
    fn wait(self: Box<Self>) -> io::Result<()>;
}

/// How a build boots its VM: on `lowers` (disks, bottom first), with `upper` on top, and
/// `mount`, read-only, if Some.
pub trait Launch {
    fn launch(
        &self,
        lowers: &[PathBuf],
        upper: &Path,
        mount: Option<&Mount>,
    ) -> io::Result<Box<dyn Vm>>;
}

/// A store of stages.
pub struct Store {
    pub dir: PathBuf,
    pub mke2fs: PathBuf,
}

impl Store {
    pub fn disk(&self, name: &str) -> PathBuf {
        self.dir.join(format!("{name}.ext4"))
    }

    /// The names of the stages in the store.
    pub fn names(&self) -> io::Result<Vec<String>> {
        let mut names = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let file = entry.file_name();
            let file = file.to_string_lossy();
            if let Some(name) = file.strip_suffix(".json")
                && !name.starts_with('.')
                && self.disk(name).exists()
            {
                names.push(name.to_string());
            }
        }
        names.sort();
        Ok(names)
    }

    /// Deletes stage `name`: its disk, then its json.
    pub fn remove(&self, name: &str) -> io::Result<()> {
        fs::remove_file(self.disk(name))?;
        fs::remove_file(self.dir.join(format!("{name}.json")))
    }

    pub fn stage(&self, name: &str) -> io::Result<Stage> {
        let path = self.dir.join(format!("{name}.json"));
        let json = fs::read(&path).map_err(|e| other(format!("{}: {e}", path.display())))?;
        serde_json::from_slice(&json).map_err(|e| other(format!("{}: {e}", path.display())))
    }

    /// The store's tags: names for its stages, each a stage's name, as `image tag` gave them.
    pub fn tags(&self) -> io::Result<BTreeMap<String, String>> {
        match fs::read(self.tags_path()) {
            Ok(json) => serde_json::from_slice(&json)
                .map_err(|e| other(format!("{}: {e}", self.tags_path().display()))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(e) => Err(other(format!("{}: {e}", self.tags_path().display()))),
        }
    }

    /// Names stage `name` `tag`, instead of whatever it named before.
    pub fn tag(&self, tag: &str, name: &str) -> io::Result<()> {
        if tag.is_empty() || tag.chars().any(char::is_control) {
            return Err(other(format!("{tag:?} isn't a tag")));
        }
        self.stage(name)?;
        self.change_tags(|tags| {
            tags.insert(tag.to_string(), name.to_string());
        })
    }

    /// Removes `tag`, leaving its stages to gc; whether there was one.
    pub fn untag(&self, tag: &str) -> io::Result<bool> {
        let mut was = false;
        self.change_tags(|tags| was = tags.remove(tag).is_some())?;
        Ok(was)
    }

    /// The stage `image` is: a tag's, else a stage of that name.
    pub fn resolve(&self, image: &str) -> io::Result<String> {
        if let Some(name) = self.tags()?.get(image) {
            return Ok(name.clone());
        }
        if self.disk(image).exists() && self.stage(image).is_ok() {
            return Ok(image.to_string());
        }
        Err(other(format!("no image {image} in {}", self.dir.display())))
    }

    fn tags_path(&self) -> PathBuf {
        self.dir.join("tags.json")
    }

    /// Reads the tags, changes them and writes them back, whole, with no other process doing the
    /// same in between (builds tag concurrently).
    fn change_tags(&self, change: impl FnOnce(&mut BTreeMap<String, String>)) -> io::Result<()> {
        let lock = fs::File::create(self.dir.join(".tags.lock"))?;
        // Released when `lock` closes.
        lock.lock()?;
        let mut tags = self.tags()?;
        change(&mut tags);
        let partial = self.dir.join(".tags.json.partial");
        fs::write(
            &partial,
            serde_json::to_vec_pretty(&tags).map_err(io::Error::other)?,
        )?;
        fs::rename(&partial, self.tags_path())
    }

    /// The disks of stage `name`'s image, bottom first, it last.
    pub fn disks(&self, name: &str) -> io::Result<Vec<PathBuf>> {
        let stage = self.stage(name)?;
        Ok(stage
            .lowers
            .iter()
            .map(|n| self.disk(n))
            .chain([self.disk(name)])
            .collect())
    }

    /// Builds `recipe`, or finds it built: the new stage's name.
    pub fn build(&self, recipe: &Recipe, launch: &dyn Launch) -> io::Result<String> {
        if let Some(reference) = &recipe.pull {
            return Err(io::Error::other(format!(
                "{reference} isn't in the store: a pulled image is imported first, and built from"
            )));
        }
        // The image it's built on, or updates.
        let parent = match recipe.update.as_ref().or(recipe.from.as_ref()) {
            Some(name) => Some((name.clone(), self.stage(name)?)),
            None => None,
        };
        let name = self.name_of(recipe)?;
        if self.disk(&name).exists() {
            return Ok(name);
        }
        let (mut lowers, mut env) = match &parent {
            Some((name, stage)) => {
                let mut lowers = stage.lowers.clone();
                if recipe.update.is_none() {
                    lowers.push(name.clone());
                }
                (lowers, stage.env.clone())
            }
            None => (Vec::new(), BTreeMap::new()),
        };
        let disks: Vec<PathBuf> = lowers.iter().map(|n| self.disk(n)).collect();
        let mut labels: BTreeMap<String, String> = parent
            .as_ref()
            .map(|(_, s)| s.labels.clone())
            .unwrap_or_default()
            .into_iter()
            .chain(recipe.labels.clone())
            .collect();
        let entrypoint = recipe
            .entrypoint
            .clone()
            .or_else(|| parent.as_ref().and_then(|(_, s)| s.entrypoint.clone()));
        let cmd = recipe
            .cmd
            .clone()
            .or_else(|| parent.as_ref().and_then(|(_, s)| s.cmd.clone()));
        let start = recipe.update.as_ref().map(|name| self.disk(name));
        self.make(&name, &disks, start, launch, recipe.mount.as_ref(), |vm| {
            for step in &recipe.steps {
                match step {
                    Step::Run {
                        run: argv,
                        env: step_env,
                        cwd,
                    } => {
                        let all = env
                            .iter()
                            .chain(step_env)
                            .map(|(k, v)| (k.clone(), v.clone()));
                        command(vm, argv, all.collect(), cwd.as_deref())?;
                    }
                    Step::Env { env: set } => env.extend(set.clone()),
                    Step::Label { label, run: argv } => {
                        let said = vm.output(Run {
                            argv: argv.clone(),
                            env: env.clone().into_iter().collect(),
                            cwd: "/".into(),
                        })?;
                        let said = String::from_utf8_lossy(&said).trim().to_string();
                        labels.insert(label.clone(), said);
                    }
                }
            }
            Ok(())
        })?;
        self.finish(
            &name,
            Stage {
                lowers: std::mem::take(&mut lowers),
                env,
                entrypoint,
                cmd,
                labels,
            },
        )?;
        Ok(name)
    }

    /// Imports `image`, each of its layers' tars as `layer` reads it (from an archive, or a
    /// registry): one stage, its layers applied on nothing. Its name is the image's, by its layers:
    /// one there already is the stage, and no layer is read.
    pub fn import<'a>(
        &self,
        image: &Image,
        layer: impl Fn(&Layer) -> io::Result<Box<dyn Read + Send + 'a>> + Sync,
        launch: &dyn Launch,
    ) -> io::Result<String> {
        let diff_ids = image.diff_ids();
        let name = hex(&Sha256::digest(
            format!("{FORMAT}\nimport\n{}\n", crate::chain_id(&diff_ids)).as_bytes(),
        ))[..32]
            .to_string();
        if self.disk(&name).exists() {
            return Ok(name);
        }
        let open = &layer;
        self.make(&name, &[], None, launch, None, |vm| {
            for layer in &image.layers {
                thread::scope(|scope| -> io::Result<()> {
                    let (reader, mut writer) = io::pipe()?;
                    let feeding = scope.spawn(move || -> io::Result<()> {
                        io::copy(&mut open(layer)?, &mut writer)?;
                        Ok(())
                    });
                    let unpacked = unpack_from(vm, "/", true, reader);
                    let fed = feeding.join().unwrap();
                    // What went wrong reading the layer comes first: unpack failing is only what
                    // followed.
                    fed.and(unpacked)
                })
                .map_err(|e| other(format!("layer {}: {e}", layer.digest)))?;
            }
            Ok(())
        })?;
        let config = &image.config;
        let env = config
            .env
            .iter()
            .flatten()
            .filter_map(|kv| kv.split_once('='))
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        self.finish(
            &name,
            Stage {
                lowers: Vec::new(),
                env,
                entrypoint: config.entrypoint.clone(),
                cmd: config.cmd.clone(),
                labels: config.labels.clone().unwrap_or_default(),
            },
        )?;
        Ok(name)
    }

    /// The name of what `recipe` builds: of the stage it's on, the content of what it mounts (not
    /// where it is), its steps, and the image's config.
    pub fn name_of(&self, recipe: &Recipe) -> io::Result<String> {
        let mount = match &recipe.mount {
            Some(m) => {
                Some(serde_json::json!({"source": tree_hash(&m.source)?, "target": m.target}))
            }
            None => None,
        };
        let mut inputs = serde_json::json!({
            "from": recipe.from,
            "mount": mount,
            "steps": recipe.steps,
            "entrypoint": recipe.entrypoint,
            "cmd": recipe.cmd,
            "labels": recipe.labels,
        });
        // Only where there is one: every other stage's name is what it was.
        if let Some(updated) = &recipe.update {
            inputs["update"] = updated.clone().into();
        }
        Ok(hex(&Sha256::digest(format!("{FORMAT}\n{inputs}\n").as_bytes()))[..32].to_string())
    }

    /// Makes stage `name`'s disk: a fresh one, or a copy of `start`, on `lowers`, in a VM `launch` boots, `steps` run
    /// through its agent; in place once the VM has stopped clean, not before.
    fn make(
        &self,
        name: &str,
        lowers: &[PathBuf],
        start: Option<PathBuf>,
        launch: &dyn Launch,
        mount: Option<&Mount>,
        steps: impl FnOnce(&dyn Vm) -> io::Result<()>,
    ) -> io::Result<()> {
        let partial = self
            .dir
            .join(format!(".{name}.ext4.{}", std::process::id()));
        let _ = fs::remove_file(&partial);
        self.forget_left();
        let result = (|| {
            match &start {
                Some(disk) => crate::copy::disk(disk, &partial)
                    .map_err(|e| other(format!("copying {}: {e}", disk.display())))?,
                None => crate::mke2fs::empty(&self.mke2fs, &partial, DISK_BYTES)?,
            }
            let vm = launch.launch(lowers, &partial, mount)?;
            let ran = steps(vm.as_ref());
            // Stopped either way, so the VM doesn't outlive the build.
            let stopped = vm.stop().map_err(|e| other(format!("stopping: {e}")));
            let ended = vm.wait();
            ran?;
            stopped?;
            ended
        })();
        match result.and_then(|()| fs::rename(&partial, self.disk(name))) {
            Ok(()) => Ok(()),
            Err(e) => {
                let _ = fs::remove_file(&partial);
                Err(e)
            }
        }
    }

    /// Deletes the disks of builds that were killed.
    fn forget_left(&self) {
        // ".NAME.ext4.PID"
        let pid = |name: &str| name.strip_prefix('.')?.split_once(".ext4.")?.1.parse().ok();
        for path in left(&self.dir, pid) {
            let _ = fs::remove_file(path);
        }
    }

    fn finish(&self, name: &str, stage: Stage) -> io::Result<()> {
        let path = self.dir.join(format!("{name}.json"));
        let json = serde_json::to_vec_pretty(&stage).unwrap();
        fs::write(&path, json).map_err(|e| other(format!("{}: {e}", path.display())))
    }
}

/// How long what a killed build leaves is kept, to see why it had to be.
const KEPT: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// The files in `dir` that a process no longer running left, over a day ago: those whose names
/// `pid` finds one in. A Ctrl-C kills a build where it stands, so it can't delete its own.
pub fn left(dir: &Path, pid: impl Fn(&str) -> Option<i32>) -> Vec<PathBuf> {
    let old = |entry: &fs::DirEntry| {
        let modified = entry.metadata().and_then(|m| m.modified()).ok()?;
        Some(modified.elapsed().ok()? > KEPT)
    };
    let gone = |pid| {
        rustix::process::Pid::from_raw(pid).is_some_and(|pid| {
            rustix::process::test_kill_process(pid) == Err(rustix::io::Errno::SRCH)
        })
    };
    let entries = fs::read_dir(dir).into_iter().flatten().flatten();
    entries
        .filter(|e| e.file_name().to_str().and_then(&pid).is_some_and(gone))
        .filter(|e| old(e) == Some(true))
        .map(|e| e.path())
        .collect()
}

/// Runs `argv` with `env`, in `cwd` (`/` if None), its output to stderr: what a build shows as
/// it goes.
fn command(
    vm: &dyn Vm,
    argv: &[String],
    env: Vec<(String, String)>,
    cwd: Option<&str>,
) -> io::Result<()> {
    let run = Run {
        argv: argv.to_vec(),
        env,
        cwd: cwd.unwrap_or("/").into(),
    };
    vm.run(run, Box::new(io::empty()))
}

fn unpack_from(
    vm: &dyn Vm,
    dir: &str,
    oci: bool,
    tar: impl Read + Send + 'static,
) -> io::Result<()> {
    let mut argv = vec!["/proc/self/exe".to_string(), "unpack".into(), dir.into()];
    if oci {
        argv.push("--oci".into());
    }
    let run = Run {
        argv,
        env: vec![],
        cwd: "/".into(),
    };
    vm.run(run, Box::new(tar))
        .map_err(|e| other(format!("unpacking into {dir}: {e}")))
}

/// Everything under `dir`, sorted, each as its path in it, its metadata and its path.
fn walk(dir: &Path) -> io::Result<Vec<(PathBuf, fs::Metadata, PathBuf)>> {
    let mut found = Vec::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(rel) = pending.pop() {
        let mut entries: Vec<_> = fs::read_dir(dir.join(&rel))
            .map_err(|e| other(format!("{}: {e}", dir.join(&rel).display())))?
            .collect::<io::Result<_>>()?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries.iter().rev() {
            let child = rel.join(entry.file_name());
            let meta = fs::symlink_metadata(entry.path())?;
            if meta.is_dir() {
                pending.push(child.clone());
            }
            found.push((child, meta, entry.path()));
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(found)
}

/// A hash of the tree at `dir`: its paths, kinds, whether executable, contents and link targets;
/// not owners or times, which a copy doesn't keep (owners) or doesn't matter (times).
fn tree_hash(dir: &Path) -> io::Result<String> {
    let mut hash = Sha256::new();
    for (rel, meta, path) in walk(dir)? {
        hash.update(rel.as_os_str().as_encoded_bytes());
        hash.update(b"\0");
        if meta.is_dir() {
            hash.update(b"d");
        } else if meta.file_type().is_symlink() {
            hash.update(b"l");
            hash.update(fs::read_link(&path)?.as_os_str().as_encoded_bytes());
        } else {
            hash.update(if meta.permissions().mode() & 0o111 != 0 {
                b"x"
            } else {
                b"f"
            });
            hash.update(Sha256::digest(fs::read(&path)?));
        }
        hash.update(b"\0");
    }
    Ok(hex(&hash.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tag_names_a_stage_until_its_moved_or_removed() {
        let dir = std::env::temp_dir().join(format!("bottle-tags-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let store = Store {
            dir: dir.clone(),
            mke2fs: "mke2fs".into(),
        };
        for name in ["aaaa", "bbbb"] {
            fs::write(store.disk(name), "").unwrap();
            let stage = serde_json::to_vec(&Stage::default()).unwrap();
            fs::write(dir.join(format!("{name}.json")), stage).unwrap();
        }
        assert!(store.tags().unwrap().is_empty());
        store.tag("localhost/bottle/base:latest", "aaaa").unwrap();
        assert_eq!(
            store.resolve("localhost/bottle/base:latest").unwrap(),
            "aaaa"
        );
        assert_eq!(store.resolve("bbbb").unwrap(), "bbbb"); // a stage by its own name
        store.tag("localhost/bottle/base:latest", "bbbb").unwrap();
        assert_eq!(
            store.resolve("localhost/bottle/base:latest").unwrap(),
            "bbbb"
        );
        assert!(store.tag("t", "cccc").is_err()); // no such stage
        assert!(store.tag("a\nb", "aaaa").is_err());
        assert!(store.untag("localhost/bottle/base:latest").unwrap());
        assert!(!store.untag("localhost/bottle/base:latest").unwrap());
        assert!(store.resolve("localhost/bottle/base:latest").is_err());
        assert_eq!(store.names().unwrap(), ["aaaa", "bbbb"]); // tags.json is no stage
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn recipes_read_as_written() {
        let recipe: Recipe = serde_json::from_str(
            r#"{"from": "abc", "mount": {"source": "/host/features", "target": "/run/features"},
                "steps": [
                {"run": ["./install.sh"], "env": {"A": "1"}, "cwd": "/run/features/python"},
                {"run": ["true"]},
                {"env": {"LANG": "C.UTF-8"}},
                {"label": "packages", "run": ["dpkg-query", "-W"]}
            ], "cmd": ["sh"]}"#,
        )
        .unwrap();
        assert_eq!(recipe.from.as_deref(), Some("abc"));
        assert_eq!(
            recipe.mount,
            Some(Mount {
                source: "/host/features".into(),
                target: "/run/features".into()
            })
        );
        assert_eq!(
            recipe.steps,
            [
                Step::Run {
                    run: vec!["./install.sh".into()],
                    env: [("A".into(), "1".into())].into(),
                    cwd: Some("/run/features/python".into()),
                },
                Step::Run {
                    run: vec!["true".into()],
                    env: BTreeMap::new(),
                    cwd: None,
                },
                Step::Env {
                    env: [("LANG".into(), "C.UTF-8".into())].into()
                },
                Step::Label {
                    label: "packages".into(),
                    run: vec!["dpkg-query".into(), "-W".into()],
                },
            ]
        );
        assert!(serde_json::from_str::<Recipe>(r#"{"steps": [{"nope": 1}]}"#).is_err());
    }

    #[test]
    fn what_a_killed_build_left_goes_after_a_day() {
        let dir = std::env::temp_dir().join(format!("bottle-left-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut gone = std::process::Command::new("true").spawn().unwrap();
        gone.wait().unwrap();
        let (gone, running) = (gone.id(), std::process::id());
        let file = |name: String, hours: u64| {
            let file = fs::File::create(dir.join(name)).unwrap();
            let age = std::time::Duration::from_secs(hours * 60 * 60);
            file.set_modified(std::time::SystemTime::now() - age)
                .unwrap();
        };
        file(format!(".old.ext4.{gone}"), 25);
        file(format!(".new.ext4.{gone}"), 23);
        file(format!(".running.ext4.{running}"), 25);
        file("stage.ext4".into(), 25);
        file("stage.json".into(), 25);
        let store = Store {
            dir: dir.clone(),
            mke2fs: "mke2fs".into(),
        };
        store.forget_left();
        let mut names: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                format!(".new.ext4.{gone}"),
                format!(".running.ext4.{running}"),
                "stage.ext4".into(),
                "stage.json".into()
            ]
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_stage_is_named_for_what_it_mounts_not_where_from() {
        let base = std::env::temp_dir().join(format!("bottle-build-{}", std::process::id()));
        let (a, b) = (base.join("a"), base.join("b"));
        for dir in [&a, &b] {
            fs::create_dir_all(dir.join("sub")).unwrap();
            fs::write(dir.join("sub/f"), "same").unwrap();
        }
        let store = Store {
            dir: base.clone(),
            mke2fs: "mke2fs".into(),
        };
        let recipe = |dir: &Path| Recipe {
            mount: Some(Mount {
                source: dir.into(),
                target: "/run/x".into(),
            }),
            ..Recipe::default()
        };
        assert_eq!(
            store.name_of(&recipe(&a)).unwrap(),
            store.name_of(&recipe(&b)).unwrap()
        );
        fs::write(b.join("sub/f"), "different").unwrap();
        assert_ne!(
            store.name_of(&recipe(&a)).unwrap(),
            store.name_of(&recipe(&b)).unwrap()
        );
        fs::remove_dir_all(&base).unwrap();
    }
}
