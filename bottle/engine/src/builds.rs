//! Bottle images: Debian, then the base feature (the bottle contract), then a bottle's features.
//! images.rs has what builds each. This works out which disks a bottle's machine is on, and has the
//! bottle-runner where the machine will be, here or on a runner, build those that are missing.
//!
//! An image is a chain of disks, each what one build wrote on the one below it (its parent), stacked
//! by overlayfs when a machine boots: Debian's, pulled, base's on it, a feature set's packages on
//! that, and the rest of its features on them. A bottle's machine has a disk of its own on the top
//! one, its root. Machines on the same disks share them, and the host's cache of them.
//!
//! Before a bottle is made, its image's apt repositories are asked whether they have newer packages
//! than it has (updates.rs). If so, apt updates the packages' disk, in a copy on the same disk, and
//! the disk on it is built again.
//!
//! Each disk bottle builds is labelled with what it was built from (INPUTS_LABEL, a hash), and the
//! environment a machine on it has (ENV_LABEL). The one to use is the newest built from what it's
//! built from now, and the top one on the packages it should be on. Nothing else about images is
//! kept on a runner, or here: its disks' labels say all of it. After a build or a deletion, the sweep
//! works out the images bottles made now would be on, there: each thread's that isn't archived, its
//! sidecar's, and each repo's next thread's (threads::wanted, through Sweeping). It deletes the rest of bottle's
//! disks that no machine is on. A paused thread whose image is stale loses nothing by it: it'd be on
//! a new one.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Instant;

use bottle_formats::image::{Build, Context, Network, OCI_ENV_LABEL};
use bottle_formats::listing::Disk;
use bottle_formats::pack::pack;
use bottle_formats::policy::Policy;
use sha2::{Digest, Sha256};

use crate::features::BASE;
use crate::features::repo::RepoFeature;
use crate::features::{self, Feature};
use crate::images::{self, Hashes, MOUNT, On, Recipe};
use crate::lock::{Held, Lock};
use crate::runners::Runner;
use crate::task::Task;
use crate::{machines, updates};

/// Every disk bottle builds records a hash of what it was built from. One whose inputs have changed
/// since is stale: it's built again when next needed, and deleted once nothing wants it.
const INPUTS_LABEL: &str = "bottle.inputs";
/// The label of a disk bottle built that's the environment of a machine on it, as a JSON object.
const ENV_LABEL: &str = "bottle.env";
/// The label of an image's disk from before bottle built on disks, which the sweep deletes.
const OLD_IMAGE_LABEL: &str = "bottle.image";
/// How big each disk bottle builds can grow, in GiB.
const BUILD_GIB: u64 = 64;
/// Held shared while a bottle's made on an image, and exclusive by the sweep, in bottle's home.
const LOCK: &str = "images.lock";

pub use crate::machines::{Image, is_gone};

/// The image a machine on `disk`, one of the disks `there`, is made on.
fn image_of(disk: &Disk, there: &[Disk]) -> Image {
    let mut chain = 1;
    let mut on = disk.parent.as_deref();
    while let Some(parent) = on.and_then(|p| there.iter().find(|d| d.name == p)) {
        chain += 1;
        on = parent.parent.as_deref();
    }
    Image {
        disk: disk.name.clone(),
        env: env_of(disk),
        chain,
    }
}

/// The environment a machine on `disk` has, as its labels say.
fn env_of(disk: &Disk) -> BTreeMap<String, String> {
    let label = (disk.labels.get(ENV_LABEL)).or_else(|| disk.labels.get(OCI_ENV_LABEL));
    label
        .and_then(|l| serde_json::from_str(l).ok())
        .unwrap_or_default()
}

/// What each disk of an image is built from: base's, and unless it's base's alone, its packages'
/// and its own.
struct Inputs {
    base: String,
    on_base: Option<(String, String)>,
}

impl Inputs {
    /// Those of the image with `features`, and repos' features, git's id for each one's directory
    /// (`trees`).
    fn of(hashes: &Hashes, features: &[Feature], trees: &[&str]) -> Result<Inputs, String> {
        let base = hashes.base_inputs()?;
        if features.is_empty() && trees.is_empty() {
            return Ok(Inputs {
                base,
                on_base: None,
            });
        }
        let packages = with_repos(hashes.packages_hash(features)?, trees);
        let shipped = if features.is_empty() {
            base.clone()
        } else {
            hashes.inputs_hash(features)?
        };
        Ok(Inputs {
            base,
            on_base: Some((packages, with_repos(shipped, trees))),
        })
    }

    /// The image's top disk in `there`, as ensure_built would find it: None if it'd build one.
    fn found<'a>(&self, there: &'a [Disk]) -> Option<&'a Disk> {
        let base = current(there, &self.base, None)?;
        let Some((packages, image)) = &self.on_base else {
            return Some(base);
        };
        let packages = current(there, packages, None)?;
        current(there, image, Some(&packages.name))
    }
}

/// The hash `shipped`, of what bottle ships, with those of repos' features' directories, if any.
fn with_repos(shipped: String, trees: &[&str]) -> String {
    if trees.is_empty() {
        return shipped;
    }
    let mut all = shipped;
    for tree in trees {
        all += &format!("\0{}\0{tree}", features::repo::ID);
    }
    crate::images::hex(&Sha256::digest(all))
}

/// What a registry's image pulled as `reference` is: that alone.
fn pulled_inputs(reference: &str) -> String {
    crate::images::hex(&Sha256::digest(format!("pull\0{reference}")))
}

/// Asks the apt repositories of an image with the features in `specs` what they have, without
/// waiting: ensure_built will want to know. For as soon as a bottle is asked for. What's wrong with a
/// spec is ensure_built's to say.
pub fn ask_for_updates(specs: &[String]) {
    if let Ok(features) = features::resolve(specs) {
        updates::ask(&images::apt_repositories(&features));
    }
}

/// The newest disk `there` built from `inputs`, and on `parent` if that's given.
fn current<'a>(there: &'a [Disk], inputs: &str, parent: Option<&str>) -> Option<&'a Disk> {
    there
        .iter()
        .filter(|d| {
            d.labels.get(INPUTS_LABEL).map(String::as_str) == Some(inputs)
                && parent.is_none_or(|p| d.parent.as_deref() == Some(p))
        })
        .max_by_key(|d| d.created)
}

/// What bottle-image kept in OLD_IMAGE_LABEL, as JSON: of it, what bottle still wants.
#[derive(serde::Deserialize)]
struct Old {
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    labels: BTreeMap<String, String>,
}

/// The label an image pulled by bottle-image had its reference in, in Old's labels.
const OLD_PULLED_LABEL: &str = "bottle.pulled";

/// The labels a disk `old` labelled, when bottle-image kept them: those of bottle's it still has
/// (its inputs, packages, and the updates tried), and its environment. A pulled one's inputs are
/// what pulling its reference would have. None if it's no such disk.
fn converted(old: &str) -> Option<BTreeMap<String, String>> {
    let old: Old = serde_json::from_str(old).ok()?;
    let env = serde_json::to_string(&old.env).ok()?;
    if let Some(reference) = old.labels.get(OLD_PULLED_LABEL) {
        return Some(BTreeMap::from([
            (INPUTS_LABEL.into(), pulled_inputs(reference)),
            (OCI_ENV_LABEL.into(), env),
        ]));
    }
    let mut labels: BTreeMap<String, String> =
        [INPUTS_LABEL, images::PACKAGES_LABEL, images::TRIED_LABEL]
            .into_iter()
            .filter_map(|k| Some((k.to_string(), old.labels.get(k)?.clone())))
            .collect();
    labels.contains_key(INPUTS_LABEL).then_some(())?;
    labels.insert(ENV_LABEL.into(), env);
    Some(labels)
}

/// Gives the disks in `there` that bottle-image made (OLD_IMAGE_LABEL) bottle's labels, there and on
/// the runner, so the images bottle had then are used, not built again. One that can't be is left
/// for the sweep. Their parents bottle-vm gave them already, from the images' disks.
fn convert_old(there: &mut [Disk], cli: &machines::Cli) -> Result<(), String> {
    for disk in there.iter_mut() {
        let Some(old) = disk.labels.get(OLD_IMAGE_LABEL) else {
            continue;
        };
        let Some(labels) = converted(old) else {
            continue;
        };
        machines::label_disk(&disk.name, &labels, &[OLD_IMAGE_LABEL], cli)?;
        disk.labels.remove(OLD_IMAGE_LABEL);
        disk.labels.extend(labels);
    }
    Ok(())
}

/// Held while a bottle's made on an image, from finding it until its machine is on it: the sweep
/// waits for none, and is skipped meanwhile.
pub struct Hold(#[allow(dead_code)] Held);

fn lock() -> Lock {
    Lock::at(crate::home().join(LOCK))
}

/// Held until it's dropped, once no sweep is going on. Whoever waits is told why, and Ctrl-C ends
/// the wait.
pub fn hold(task: &Task) -> Result<Hold, String> {
    let held = lock().share(task, |sweeping| {
        crate::task::say!(
            task,
            "images",
            "Waiting for bottle to finish {sweeping} (Ctrl-C to give up)..."
        );
    })?;
    Ok(Hold(held))
}

/// Build the base image with the features in `specs`, and those of `repos`, in order, on
/// `runner`, and what's under it, if missing or stale there, or if its packages are out of date.
/// Return it, and whether anything was built: if so, it's for the bottle made on it to `sweep`, once
/// its machine is on it.
pub fn ensure_built(
    specs: &[String],
    repos: &[RepoFeature],
    runner: &Runner,
) -> Result<(Image, bool), String> {
    let features = features::resolve(specs)?;
    match build_missing(&features, repos, runner) {
        Err(e) if is_gone(&e) => build_missing(&features, repos, runner),
        done => done,
    }
}

/// The image, and whether anything was built for it.
fn build_missing(
    features: &[Feature],
    repos: &[RepoFeature],
    runner: &Runner,
) -> Result<(Image, bool), String> {
    let words = |of: fn(&RepoFeature) -> &str| repos.iter().map(of).collect::<Vec<_>>();
    let (keys, trees) = (words(|r| &r.repo), words(|r| &r.tree));
    let mut there: Vec<Disk> = machines::disks(&runner.cli)?.into_values().collect();
    convert_old(&mut there, &runner.cli)?;
    let all = Inputs::of(&Hashes::default(), features, &trees)?;

    let (tag, inputs) = (images::tag(BASE), all.base);
    let (base, mut built) = match current(&there, &inputs, None) {
        Some(disk) => (disk.clone(), false),
        None => {
            say_building(&tag, runner);
            let recipe = images::base()?;
            let made = build(&features::dir(), &tag, &inputs, recipe, &mut there, runner)?;
            (made, true)
        }
    };
    let Some((packages_in, image_in)) = all.on_base else {
        // Up to date, if it was just built.
        if built {
            return Ok((image_of(&base, &there), true));
        }
        let (base, updated) = up_to_date(base, &tag, features, &mut there, runner)?;
        return Ok((image_of(&base, &there), updated));
    };

    let (tag, inputs) = (images::packages_tag(features, &keys), packages_in);
    let packages = match current(&there, &inputs, None) {
        Some(disk) => {
            let (disk, updated) = up_to_date(disk.clone(), &tag, features, &mut there, runner)?;
            built |= updated;
            disk
        }
        None => {
            built = true;
            build_with(&tag, &inputs, repos, &mut there, runner, |repos| {
                images::packages_with(&base.name, features, repos)
            })?
        }
    };

    let (tag, inputs) = (images::image_tag(features, &keys), image_in);
    match current(&there, &inputs, Some(&packages.name)) {
        Some(disk) => Ok((image_of(disk, &there), built)),
        None => {
            let disk = build_with(&tag, &inputs, repos, &mut there, runner, |repos| {
                images::image_with(&packages.name, features, repos)
            })?;
            Ok((image_of(&disk, &there), true))
        }
    }
}

fn say_building(tag: &str, runner: &Runner) {
    crate::task::say!(
        runner.task(),
        "images",
        "Building {tag}{}...",
        place(runner)
    );
}

/// Build `tag` from the recipe `recipe` makes of the repos' features, each extracted.
fn build_with(
    tag: &str,
    inputs: &str,
    repos: &[RepoFeature],
    there: &mut Vec<Disk>,
    runner: &Runner,
    recipe: impl FnOnce(&[(Feature, &RepoFeature)]) -> Result<Recipe, String>,
) -> Result<Disk, String> {
    say_building(tag, runner);
    if repos.is_empty() {
        return build(&features::dir(), tag, inputs, recipe(&[])?, there, runner);
    }
    // The features bottle ships and the repos', in one directory to send.
    let context = Staged::new()?;
    copy_into(&features::dir(), context.path())?;
    let mut theirs = Vec::new();
    for (n, found) in repos.iter().enumerate() {
        let id = features::repo::id(n);
        features::repo::free(&features::dir(), &id)?;
        theirs.push((found.extract(context.path(), &id)?, found));
    }
    build(context.path(), tag, inputs, recipe(&theirs)?, there, runner)
}

/// `disk` (base's, or the packages of `features`, of `tag`), or if its repositories have newer
/// packages than it has, the disk that has them, built on `runner`; and whether that was built. If
/// one can't be asked, that's said, and what the disk has from it is what there is.
fn up_to_date(
    disk: Disk,
    tag: &str,
    features: &[Feature],
    there: &mut Vec<Disk>,
    runner: &Runner,
) -> Result<(Disk, bool), String> {
    let label = |name: &str| {
        let label = disk.labels.get(name);
        label.map(String::as_str).unwrap_or_default()
    };
    let found = updates::found(
        label(images::PACKAGES_LABEL),
        label(images::TRIED_LABEL),
        &images::apt_repositories(features),
    );
    if !found.unanswered.is_empty() {
        crate::task::say!(
            runner.task(),
            "images",
            "bottle: couldn't check for newer packages: {}",
            found.unanswered.join("; ")
        );
    }
    if found.updates.is_empty() {
        return Ok((disk, false));
    }
    let said: Vec<String> = found
        .updates
        .iter()
        .map(|u| format!("{} {} to {}", u.name, u.from, u.to))
        .collect();
    crate::task::say!(
        runner.task(),
        "images",
        "Updating {tag}{}: {}...",
        place(runner),
        said.join(", ")
    );
    let tried: Vec<String> = found.updates.iter().map(updates::Update::tried).collect();
    let recipe = images::update(&disk.name, features, &tried.join(" "));
    let inputs = label(INPUTS_LABEL).to_string();
    let updated = build(&features::dir(), tag, &inputs, recipe, there, runner)?;
    Ok((updated, true))
}

/// The disk `name` there.
fn named<'a>(there: &'a [Disk], name: &str) -> Result<&'a Disk, String> {
    there
        .iter()
        .find(|d| d.name == name)
        .ok_or_else(|| format!("no disk {name}"))
}

/// A new disk's name: `what`'s words (a tag's, without its repository, or a `:latest`), and a few
/// random letters: "base-with-cc-rust-0f3a9c1e".
fn new_name(what: &str) -> String {
    let what = what.rsplit('/').next().unwrap_or(what);
    let words: String = (what.trim_end_matches(":latest"))
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let words: Vec<&str> = words.split('-').filter(|w| !w.is_empty()).collect();
    let random = crate::uuid();
    format!("{}-{}", words.join("-"), &random[..8])
}

/// Build `recipe` as a disk of `tag` on `runner`, its steps given what's in `context`. `inputs` is
/// the hash of what it's built from, recorded as a label, as is the environment its steps leave. It's
/// added to `there`.
///
/// The build reaches the public network, with none of the features' credentials, and nothing routed to
/// bottle serve. Every feature's apt repositories are kept.
fn build(
    context: &Path,
    tag: &str,
    inputs: &str,
    recipe: Recipe,
    there: &mut Vec<Disk>,
    runner: &Runner,
) -> Result<Disk, String> {
    let (how, below) = match &recipe.on {
        On::Pull(reference) => {
            let pulled = match current(there, &pulled_inputs(reference), None) {
                Some(disk) => disk.clone(),
                None => pull(reference, there, runner)?,
            };
            ("--parent", pulled)
        }
        On::Disk(name) => ("--parent", named(there, name)?.clone()),
        On::Update(name) => ("--copy", named(there, name)?.clone()),
    };
    let (steps, env) = images::wire(&recipe.steps, env_of(&below));
    let mut labels = recipe.labels.clone();
    labels.insert(INPUTS_LABEL.into(), inputs.into());
    let env = serde_json::to_string(&env).map_err(|e| e.to_string())?;
    labels.insert(ENV_LABEL.into(), env);
    let name = new_name(tag);
    let mut args = vec!["build".to_string(), name, how.into(), below.name.clone()];
    if how == "--parent" {
        args.extend(["--size".into(), BUILD_GIB.to_string()]);
    }
    for (key, value) in &labels {
        args.extend(["--label".into(), format!("{key}={value}")]);
    }
    let tar = pack(context).map_err(|e| format!("{}: {e}", context.display()))?;
    let asked = Build {
        steps,
        context: Some(Context {
            target: MOUNT.into(),
            bytes: tar.len() as u64,
        }),
        network: Network::Policy(Policy {
            cache: images::build_cached()?,
            ..Policy::default()
        }),
    };
    let mut progress = Progress::new(runner.task(), tag);
    let built = machines::build(&args, &asked, &tar, &runner.cli, &mut |said| {
        progress.say(said)
    });
    progress.ended(built.as_ref().map_or_else(String::as_str, |_| "built"));
    let disk = built.map_err(|e| {
        if is_gone(&e) || runner.task().check().is_err() {
            e
        } else {
            format!("building {tag}: {e}")
        }
    })?;
    there.push(disk.clone());
    Ok(disk)
}

/// The registry's image `reference`, pulled onto a disk of its own on `runner`, added to `there`.
fn pull(reference: &str, there: &mut Vec<Disk>, runner: &Runner) -> Result<Disk, String> {
    crate::task::say!(runner.task(), "images", "Pulling {reference}...");
    let name = new_name(reference.split([':', '@']).next().unwrap_or(reference));
    let inputs = format!("{INPUTS_LABEL}={}", pulled_inputs(reference));
    let size = BUILD_GIB.to_string();
    let args = [
        "oci", "pull", reference, &name, "--size", &size, "--label", &inputs,
    ];
    let disk =
        machines::pull(&args, &runner.cli).map_err(|e| format!("pulling {reference}: {e}"))?;
    there.push(disk.clone());
    Ok(disk)
}

fn place(runner: &Runner) -> String {
    if runner.name == crate::runners::LOCAL {
        String::new()
    } else {
        format!(" on runner {}", runner.name)
    }
}

/// An image to keep on `runner`: with the features `features` (specs, as a spec has them), and
/// those of `repos`, as a bottle that's to be made there would have.
#[derive(Debug, Clone)]
pub struct Wanted {
    pub runner: String,
    pub features: Vec<String>,
    pub repos: Vec<RepoFeature>,
}

/// The top disks in `there` of the images `wanted` there, as they'd be found now: what's stale
/// isn't one, since a bottle made would be on another. Each feature read and hashed once. One
/// that can't be is wanted by nothing: no bottle can be made of it.
fn tops(there: &[Disk], wanted: &[&Wanted]) -> Vec<String> {
    let hashes = Hashes::default();
    let mut resolved: BTreeMap<&[String], Option<Vec<Feature>>> = BTreeMap::new();
    let mut tops = BTreeSet::new();
    for want in wanted {
        let features = resolved
            .entry(&want.features)
            .or_insert_with(|| features::resolve(&want.features).ok());
        let Some(features) = features else { continue };
        let trees: Vec<&str> = want.repos.iter().map(|r| r.tree.as_str()).collect();
        let found = Inputs::of(&hashes, features, &trees).map(|i| i.found(there).cloned());
        if let Ok(Some(top)) = found {
            tops.insert(top.name);
        }
    }
    tops.into_iter().collect()
}

/// What the sweep asks of what's above it, threads, which knows what's wanted. main gives it once,
/// before anything's done, as bottle serve's needs are given.
pub struct Sweeping {
    /// The images bottles made now would be on, each on the runner it'd be made on.
    pub wanted: fn() -> Result<Vec<Wanted>, String>,
    /// What's deleted on the runner named before the images: the sidecars left by threads that have
    /// no bottle, so what they were on can go too.
    pub first: fn(&Task, &str),
}

static SWEEPING: OnceLock<Sweeping> = OnceLock::new();

/// Gives the sweep what it asks of threads. Without it, sweep deletes nothing.
pub fn sweeping(given: Sweeping) {
    let _ = SWEEPING.set(given);
}

/// Deletes the sidecars left on `runner` by threads that have no bottle, then bottle's disks there
/// that nothing wants: neither a machine there, nor a bottle that'd be made there now (Sweeping's
/// wanted), nor what either is on. Best effort, and says what fails: it's skipped
/// while the runner's detached, or a bottle's being made on an image, and the next one catches up.
pub fn sweep(runner: &Runner) {
    if crate::runner::detached().is_ok_and(|d| d.get(&runner.name).copied().unwrap_or(false)) {
        return;
    }
    if let Err(e) = try_sweep(runner) {
        crate::task::say!(
            runner.task(),
            "images",
            "bottle: couldn't remove stale images{}: {e}",
            place(runner)
        );
    }
}

fn try_sweep(runner: &Runner) -> Result<(), String> {
    let Some(sweeping) = SWEEPING.get() else {
        return Ok(());
    };
    let Some(_held) = lock().try_take("removing stale images")? else {
        return Ok(());
    };
    // First, so what they were on can go too. Each one's deletion sweeps again, which finds the lock
    // held, and leaves it to this one.
    (sweeping.first)(runner.task(), &runner.name);
    let mut there: Vec<Disk> = machines::disks(&runner.cli)?.into_values().collect();
    // Else they'd be found by nothing, so wanted by nothing.
    convert_old(&mut there, &runner.cli)?;
    if unwanted(&there, &[]).is_empty() {
        return Ok(());
    }
    let wanted = crate::timing::span("which images are wanted", sweeping.wanted)?;
    let here: Vec<&Wanted> = wanted.iter().filter(|w| w.runner == runner.name).collect();
    let gone = unwanted(&there, &tops(&there, &here));
    if gone.is_empty() {
        return Ok(());
    }
    machines::remove_disks(&gone, &runner.cli)?;
    crate::task::say!(
        runner.task(),
        "images",
        "Removed stale image disks{}: {}",
        place(runner),
        gone.join(", ")
    );
    Ok(())
}

/// Bottle's disks `there` that nobody wants, children before their parents: built or pulled by
/// bottle (INPUTS_LABEL, or OLD_IMAGE_LABEL), and neither one a machine has (`machine`), one of
/// those to `keep`, nor under either, or under a disk that isn't bottle's.
fn unwanted(there: &[Disk], keep: &[String]) -> Vec<String> {
    let parent: BTreeMap<&str, Option<&str>> = there
        .iter()
        .map(|d| (d.name.as_str(), d.parent.as_deref()))
        .collect();
    let ours =
        |d: &&Disk| d.labels.contains_key(INPUTS_LABEL) || d.labels.contains_key(OLD_IMAGE_LABEL);
    let mut wanted = BTreeSet::new();
    let kept = (there.iter())
        .filter(|d| d.machine.is_some() || !ours(d))
        .map(|d| d.name.as_str());
    for top in kept.chain(keep.iter().map(String::as_str)) {
        let mut at = Some(top);
        while let Some(name) = at.filter(|n| wanted.insert(*n)) {
            at = parent.get(name).copied().flatten();
        }
    }
    let mut gone: Vec<&Disk> = (there.iter().filter(ours))
        .filter(|d| !wanted.contains(d.name.as_str()))
        .collect();
    // Children first: a disk's never deleted while one's on it.
    let depth = |d: &Disk| {
        let (mut depth, mut at) = (0, d.parent.as_deref());
        while let Some(name) = at.filter(|_| depth < there.len()) {
            depth += 1;
            at = parent.get(name).copied().flatten();
        }
        depth
    };
    gone.sort_by_key(|d| (std::cmp::Reverse(depth(d)), d.name.clone()));
    gone.into_iter().map(|d| d.name.clone()).collect()
}

/// What a build says, passed on as it comes to whoever asked, and to a log of the build's own (log::build),
/// each line after how long the build had taken when the line began: "[12.3s] ".
struct Progress {
    task: Task,
    began: Instant,
    /// Whether what's said next begins a line.
    fresh: bool,
    log: Option<File>,
}

impl Progress {
    /// Of a build of `tag`, which is starting.
    fn new(task: &Task, tag: &str) -> Progress {
        // Never fails a build: one without is as good.
        let mut log = crate::log::build().ok();
        if let Some((log, path)) = &mut log {
            let _ = writeln!(log, "Building {tag}");
            crate::log::write("images", &format!("{tag}'s build is in {}", path.display()));
        }
        Progress {
            task: task.clone(),
            began: Instant::now(),
            fresh: true,
            log: log.map(|(log, _)| log),
        }
    }

    fn say(&mut self, said: &[u8]) {
        let stamped = stamped(&mut self.fresh, self.began, said);
        // Neither failing stops the other, or the build.
        if let Some(log) = &mut self.log {
            let _ = log.write_all(&stamped);
        }
        self.task.output(&stamped);
    }

    /// How the build ended, in its log: whoever asked for it says so.
    fn ended(mut self, how: &str) {
        let stamped = stamped(&mut true, self.began, format!("Ended: {how}\n").as_bytes());
        if let Some(log) = &mut self.log {
            let _ = log.write_all(&stamped);
        }
    }
}

/// `said`, each line that begins in it after how long it's been since `began`. `fresh` is whether it
/// begins one itself, and then whether what comes next does.
fn stamped(fresh: &mut bool, began: Instant, said: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(said.len() + 16);
    for part in said.split_inclusive(|&b| b == b'\n') {
        if *fresh {
            out.extend(format!("[{:.1}s] ", began.elapsed().as_secs_f64()).bytes());
        }
        out.extend(part);
        *fresh = part.ends_with(b"\n");
    }
    out
}

/// A directory of a build's own, removed when it's dropped.
struct Staged(PathBuf);

impl Staged {
    fn new() -> Result<Staged, String> {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "bottle-context-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Staged(path))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Everything in `from` copied into `to`, modes kept.
fn copy_into(from: &Path, to: &Path) -> Result<(), String> {
    let copied = std::process::Command::new("cp")
        .arg("-Rp")
        .arg(from.join("."))
        .arg(to)
        .output()
        .map_err(|e| format!("cp: {e}"))?;
    if !copied.status.success() {
        return Err(format!(
            "copying {}: {}",
            from.display(),
            String::from_utf8_lossy(&copied.stderr).trim()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::time::{Duration, Instant};

    use bottle_formats::listing::Disk;

    use super::{
        ENV_LABEL, INPUTS_LABEL, OCI_ENV_LABEL, OLD_IMAGE_LABEL, converted, current, env_of,
        new_name, pulled_inputs, stamped, unwanted,
    };

    fn disk(name: &str, parent: Option<&str>, labels: &[(&str, &str)], created: u64) -> Disk {
        Disk {
            name: name.into(),
            parent: parent.map(String::from),
            labels: (labels.iter())
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            created,
            ..Disk::default()
        }
    }

    #[test]
    fn a_builds_lines_say_when_they_began_however_they_come() {
        let began = Instant::now() - Duration::from_millis(12_300);
        let (mut fresh, mut out) = (true, Vec::new());
        for said in ["Fetch", "ing\nDone\n\n", "no newline"] {
            out.extend(stamped(&mut fresh, began, said.as_bytes()));
        }
        let out = String::from_utf8(out).unwrap();
        // However long this took to run.
        let lines: Vec<&str> = out
            .split('\n')
            .map(|l| {
                let (time, rest) = l.strip_prefix('[').unwrap().split_once("s] ").unwrap();
                assert!(time.parse::<f64>().unwrap() >= 12.3, "{l}");
                assert_eq!(time.split_once('.').unwrap().1.len(), 1, "{l}");
                rest
            })
            .collect();
        assert_eq!(lines, ["Fetching", "Done", "", "no newline"]);
    }

    #[test]
    fn a_disks_name_is_its_tags_words_and_random_ones() {
        let named = |tag: &str| {
            let name = new_name(tag);
            let (words, random) = name.rsplit_once('-').unwrap();
            assert_eq!(random.len(), 8, "{name}");
            assert!(bottle_disk_name(&name), "{name}");
            words.to_string()
        };
        assert_eq!(named("localhost/bottle/base:latest"), "base");
        assert_eq!(
            named("localhost/bottle/base:with-cc.rust"),
            "base-with-cc-rust"
        );
        assert_eq!(named("debian"), "debian");
        assert_ne!(new_name("base"), new_name("base"));
    }

    /// As bottle-disk's is_name has it.
    fn bottle_disk_name(name: &str) -> bool {
        !name.starts_with('.')
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
    }

    #[test]
    fn what_bottle_image_labelled_is_labelled_as_bottle_does_now() {
        let built = r#"{"tag": "localhost/bottle/base:with-tools", "lowers": ["a", "b"],
            "env": {"LANG": "C.UTF-8"}, "entrypoint": ["sleep"], "labels": {
            "bottle.inputs": "in", "bottle.packages": "jq 1", "bottle.features": "tools",
            "bottle.repo": "r"}}"#;
        let labels = converted(built).unwrap();
        assert_eq!(
            labels,
            BTreeMap::from([
                (INPUTS_LABEL.to_string(), "in".to_string()),
                ("bottle.packages".into(), "jq 1".into()),
                (ENV_LABEL.into(), r#"{"LANG":"C.UTF-8"}"#.into()),
            ])
        );
        let pulled = r#"{"tag": "", "lowers": [], "env": {"PATH": "/bin"},
            "labels": {"bottle.pulled": "debian:trixie-slim", "maintainer": "x"}}"#;
        assert_eq!(
            converted(pulled).unwrap(),
            BTreeMap::from([
                (
                    INPUTS_LABEL.to_string(),
                    pulled_inputs("debian:trixie-slim")
                ),
                (OCI_ENV_LABEL.into(), r#"{"PATH":"/bin"}"#.into()),
            ])
        );
        // Not what it'd have made, nor anything bottle can use.
        assert_eq!(converted(r#"{"tag": "x", "labels": {}}"#), None);
        assert_eq!(converted("not json"), None);
    }

    #[test]
    fn the_current_disk_is_the_newest_from_its_inputs_on_what_its_on() {
        let built = |name: &str, inputs: &str, parent: &str, created: u64| {
            disk(name, Some(parent), &[(INPUTS_LABEL, inputs)], created)
        };
        // Its inputs changed, then changed back: made again it would be `b`, which is there.
        let there = [
            built("a", "x", "p", 1),
            built("b", "x", "q", 2),
            built("c", "y", "q", 3),
            disk("d", Some("q"), &[], 4),
        ];
        let is = |inputs, parent| current(&there, inputs, parent).map(|d| d.name.as_str());
        assert_eq!(is("x", None), Some("b"));
        assert_eq!(is("x", Some("p")), Some("a"));
        assert_eq!(is("y", None), Some("c"));
        assert_eq!(is("z", None), None);
        assert_eq!(is("y", Some("p")), None);
    }

    #[test]
    fn a_machine_has_its_images_environment_from_its_top_disk_or_the_pulled_one() {
        let env = |labels: &[(&str, &str)]| env_of(&disk("d", None, labels, 0));
        let built = r#"{"A":"1","PATH":"/bin"}"#;
        let pulled = r#"{"PATH":"/usr/bin"}"#;
        let vars = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        assert_eq!(
            env(&[(ENV_LABEL, built), (OCI_ENV_LABEL, pulled)]),
            vars(&[("A", "1"), ("PATH", "/bin")])
        );
        assert_eq!(
            env(&[(OCI_ENV_LABEL, pulled)]),
            vars(&[("PATH", "/usr/bin")])
        );
        assert_eq!(env(&[]), BTreeMap::new());
    }

    #[test]
    fn the_sweep_takes_bottles_disks_nothing_wants_children_first() {
        let ours = |name: &str, parent: Option<&str>| disk(name, parent, &[(INPUTS_LABEL, "x")], 0);
        let mounted = |mut d: Disk| {
            d.machine = Some("m".into());
            d
        };
        let there = [
            ours("debian", None),
            ours("base", Some("debian")),
            ours("packages", Some("base")),
            ours("image", Some("packages")),
            // A machine's root, on an older image.
            ours("old-base", Some("debian")),
            ours("old-image", Some("old-base")),
            mounted(disk("root", Some("old-image"), &[], 0)),
            // What a paused thread resumes on.
            ours("paused", Some("base")),
            // Nothing wants these.
            ours("stale-packages", Some("base")),
            ours("stale-image", Some("stale-packages")),
            ours("pulled-before", None),
            disk("before", None, &[(OLD_IMAGE_LABEL, "{}")], 0),
            // Someone else's: kept, and what it's on.
            disk("theirs", Some("image"), &[], 0),
            disk("data", None, &[], 0),
        ];
        assert_eq!(
            unwanted(&there, &["paused".to_string()]),
            ["stale-image", "stale-packages", "before", "pulled-before"]
        );
    }
}
