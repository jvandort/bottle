//! Bottle images: Debian, then the base feature (the bottle contract), then a bottle's features.
//! images.rs has what builds each. This works out which a bottle's machine takes, and has the
//! bottle-runner where the machine will be, here or on a runner, build those that are missing.
//!
//! An image is disks, each what one build wrote on top of those below it, stacked by overlayfs when a
//! machine boots. Machines on the same disks share them, and the host's cache of them: every bottle's
//! image is Debian's disk, base's on it, its features' packages on that, and the rest of its features
//! on them.
//!
//! Before a bottle is made, its image's apt repositories are asked whether they have newer packages
//! than it has (updates.rs). If so, apt updates the packages' disk, in a copy that makes a new image
//! of the same tag, and the disk on it is built again.
//!
//! An image is current when it's the last one made of its tag from what it's built from now (its
//! inputs, a label), on what it should be on. The others are stale: once something's been
//! built, or a bottle is deleted, bottle names them, and bottle-runner deletes those no machine is on.
//! Nothing else about images is kept, here or there: a disk's labels say all of it.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

use bottle_formats::image::{Build, Context, Image, Network, On, Recipe};
use bottle_formats::pack::pack;
use bottle_formats::policy::Policy;

use crate::features::BASE;
use crate::features::repo::RepoFeature;
use crate::features::{self, Feature};
use crate::images::{self, FEATURES_LABEL, MOUNT, REPOSITORY};
use crate::runners::Runner;
use crate::{machines, updates};

/// Every image bottle builds records a hash of what it was built from. An image whose inputs have
/// changed since is stale: it's rebuilt when next needed, and deleted once no machine uses it.
const INPUTS_LABEL: &str = "bottle.inputs";

/// What the base image with `features` is built from: base's alone, without any; and with
/// repos' features, git's id for each one's directory (`repos`) too.
fn inputs_of(features: &[Feature], repos: &[&str]) -> Result<String, String> {
    let shipped = if features.is_empty() {
        images::base_inputs()?
    } else {
        images::inputs_hash(features)?
    };
    Ok(with_repos(shipped, repos))
}

/// The hash `shipped`, of what bottle ships, with those of repos' features' directories, if any.
fn with_repos(shipped: String, trees: &[&str]) -> String {
    if trees.is_empty() {
        return shipped;
    }
    use sha2::{Digest, Sha256};
    let mut all = shipped;
    for tree in trees {
        all += &format!("\0{}\0{tree}", features::repo::ID);
    }
    let digest = Sha256::digest(all);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// What the packages of an image with `features` are built from, and with repos' features, their
/// directories (`repos`) too, whatever of them changed.
fn packages_inputs(features: &[Feature], repos: &[&str]) -> Result<String, String> {
    Ok(with_repos(images::packages_hash(features)?, repos))
}

/// Asks the apt repositories of an image with the features in `specs` what they have, without
/// waiting: ensure_built will want to know. For as soon as a bottle is asked for. What's wrong with a
/// spec is ensure_built's to say.
pub fn ask_for_updates(specs: &[String]) {
    if let Ok(features) = features::resolve(specs) {
        updates::ask(&images::apt_repositories(&features));
    }
}

/// The last image made of `tag` from `inputs`, and on `below` if that's given.
fn current<'a>(
    images: &'a [Image],
    tag: &str,
    inputs: &str,
    below: Option<&Image>,
) -> Option<&'a Image> {
    images.iter().rev().find(|i| {
        i.tag == tag
            && i.labels.get(INPUTS_LABEL).map(String::as_str) == Some(inputs)
            && below.is_none_or(|b| i.below() == b.disks)
    })
}

/// Whether `failure` is that an image wasn't there: found, then deleted by another bottle process that
/// found it stale.
pub fn is_gone(failure: &str) -> bool {
    failure.starts_with("no image ")
}

/// Build the base image with the features in `specs`, and those of `repos`, in order, on
/// `runner`, and what's under it, if missing or stale there, or if its packages are out of date.
/// Return its name there.
pub fn ensure_built(
    specs: &[String],
    repos: &[RepoFeature],
    runner: &Runner,
) -> Result<String, String> {
    let features = features::resolve(specs)?;
    let (image, built) = match build_missing(&features, repos, runner) {
        Err(e) if is_gone(&e) => build_missing(&features, repos, runner),
        done => done,
    }?;
    if built && let Err(e) = remove_stale(runner) {
        crate::log::say!("images", "bottle: couldn't remove stale images: {e}");
    }
    Ok(image.name)
}

/// The image, and whether anything was built for it.
fn build_missing(
    features: &[Feature],
    repos: &[RepoFeature],
    runner: &Runner,
) -> Result<(Image, bool), String> {
    let words = |of: fn(&RepoFeature) -> &str| repos.iter().map(of).collect::<Vec<_>>();
    let (keys, trees) = (words(|r| &r.repo), words(|r| &r.tree));
    let there = machines::images(&runner.cli)?;

    let (tag, inputs) = (images::tag(BASE), images::base_inputs()?);
    let (base, mut built) = match current(&there, &tag, &inputs, None) {
        Some(image) => (image.clone(), false),
        None => {
            say_building(&tag, runner);
            let recipe = images::base()?;
            (
                build(&features::dir(), &tag, &inputs, recipe, runner)?,
                true,
            )
        }
    };
    if features.is_empty() && repos.is_empty() {
        // Up to date, if it was just built.
        return if built {
            Ok((base, true))
        } else {
            up_to_date(base, features, runner)
        };
    }

    let tag = images::packages_tag(features, &keys);
    let inputs = packages_inputs(features, &trees)?;
    let packages = match current(&there, &tag, &inputs, None) {
        Some(image) => {
            let (image, updated) = up_to_date(image.clone(), features, runner)?;
            built |= updated;
            image
        }
        None => {
            built = true;
            build_with(&tag, &inputs, repos, runner, |repos| {
                images::packages_with(&base.name, features, repos)
            })?
        }
    };

    let tag = images::image_tag(features, &keys);
    let inputs = inputs_of(features, &trees)?;
    match current(&there, &tag, &inputs, Some(&packages)) {
        Some(image) => Ok((image.clone(), built)),
        None => {
            let image = build_with(&tag, &inputs, repos, runner, |repos| {
                images::image_with(&packages.name, features, repos)
            })?;
            Ok((image, true))
        }
    }
}

fn say_building(tag: &str, runner: &Runner) {
    crate::log::say!("images", "Building {tag}{}...", place(runner));
}

/// Build `tag` from the recipe `recipe` makes of the repos' features, each extracted.
fn build_with(
    tag: &str,
    inputs: &str,
    repos: &[RepoFeature],
    runner: &Runner,
    recipe: impl FnOnce(&[(Feature, &RepoFeature)]) -> Result<Recipe, String>,
) -> Result<Image, String> {
    say_building(tag, runner);
    if repos.is_empty() {
        return build(&features::dir(), tag, inputs, recipe(&[])?, runner);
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
    build(context.path(), tag, inputs, recipe(&theirs)?, runner)
}

/// `image` (base's, or the packages of `features`), or if its repositories have newer packages than it
/// has, the image that has them, built on `runner`; and whether that was built. If one can't be asked,
/// that's said, and what the image has from it is what there is.
fn up_to_date(
    image: Image,
    features: &[Feature],
    runner: &Runner,
) -> Result<(Image, bool), String> {
    let label = |name: &str| {
        let label = image.labels.get(name);
        label.map(String::as_str).unwrap_or_default()
    };
    let found = updates::found(
        label(images::PACKAGES_LABEL),
        label(images::TRIED_LABEL),
        &images::apt_repositories(features),
    );
    if !found.unanswered.is_empty() {
        crate::log::say!(
            "images",
            "bottle: couldn't check for newer packages: {}",
            found.unanswered.join("; ")
        );
    }
    if found.updates.is_empty() {
        return Ok((image, false));
    }
    let said: Vec<String> = found
        .updates
        .iter()
        .map(|u| format!("{} {} to {}", u.name, u.from, u.to))
        .collect();
    let tag = &image.tag;
    crate::log::say!(
        "images",
        "Updating {tag}{}: {}...",
        place(runner),
        said.join(", ")
    );
    let tried: Vec<String> = found.updates.iter().map(updates::Update::tried).collect();
    let recipe = images::update(&image.name, features, &tried.join(" "));
    let inputs = label(INPUTS_LABEL);
    let updated = build(&features::dir(), tag, inputs, recipe, runner)?;
    Ok((updated, true))
}

/// Build `recipe` as an image of `tag` on `runner`, its steps given what's in `context`. `inputs` is the
/// hash of what it's built from, recorded as a label.
///
/// The build reaches the public network, with none of the features' credentials, and nothing routed to
/// bottle serve. Every feature's apt repositories are kept.
fn build(
    context: &Path,
    tag: &str,
    inputs: &str,
    mut recipe: Recipe,
    runner: &Runner,
) -> Result<Image, String> {
    if let On::Pull(reference) = &recipe.on {
        crate::log::say!("images", "Pulling {reference}...");
    }
    recipe.labels.insert(INPUTS_LABEL.into(), inputs.into());
    let tar = pack(context).map_err(|e| format!("{}: {e}", context.display()))?;
    let asked = Build {
        tag: tag.into(),
        recipe,
        context: Some(Context {
            target: MOUNT.into(),
            bytes: tar.len() as u64,
        }),
        network: Network::Policy(Policy {
            cache: images::build_cached()?,
            ..Policy::default()
        }),
    };
    let mut progress = Progress::new(tag);
    let built = machines::build(&asked, &tar, &runner.cli, &mut |said| progress.say(said));
    progress.ended(built.as_ref().map_or_else(String::as_str, |_| "built"));
    built.map_err(|e| {
        if is_gone(&e) || crate::interrupt::check().is_err() {
            e
        } else {
            format!("building {tag}: {e}")
        }
    })
}

fn place(runner: &Runner) -> String {
    if runner.name == crate::runners::LOCAL {
        String::new()
    } else {
        format!(" on runner {}", runner.name)
    }
}

/// Deletes the images on `runner` that aren't current, but for what machines there are on, and says
/// which tags that leaves none of.
pub fn remove_stale(runner: &Runner) -> Result<(), String> {
    let there = machines::images(&runner.cli)?;
    let gone = machines::remove_images(&stale(&there), &runner.cli)?;
    let (gone, left): (Vec<&Image>, Vec<&Image>) =
        there.iter().partition(|i| gone.contains(&i.name));
    let tags: BTreeSet<&str> = gone.iter().map(|i| i.tag.as_str()).collect();
    for tag in tags {
        if left.iter().all(|i| i.tag != tag) {
            crate::log::say!("images", "Removed stale image {tag}");
        }
    }
    Ok(())
}

/// The names of the images `there` that aren't current: from inputs that have changed, or not the last
/// of their tag from theirs. Someone else's, which has no inputs and expects none, isn't stale.
fn stale(there: &[Image]) -> Vec<String> {
    let is_stale = |image: &&Image| {
        let inputs = image.labels.get(INPUTS_LABEL);
        let last = inputs.and_then(|inputs| current(there, &image.tag, inputs, None));
        inputs != expected_inputs(&image.tag, &image.labels).as_ref()
            || last.is_some_and(|last| last.name != image.name)
    };
    there
        .iter()
        .filter(is_stale)
        .map(|i| i.name.clone())
        .collect()
}

/// The inputs hash an image with this tag and labels should have now; None if it can't be built
/// any more.
///
/// An image with repos' features is checked against the features bottle ships as they are now, and
/// its repos' features as they were built: which commit is current is a bottle's to say, not the
/// image's, so only a build replaces it (in its tag's place). One for a repo bottle no longer knows
/// goes.
fn expected_inputs(tag: &str, labels: &BTreeMap<String, String>) -> Option<String> {
    let packages = tag.starts_with(&format!("{REPOSITORY}/{}:", images::PACKAGES));
    if !packages && !tag.starts_with(&format!("{REPOSITORY}/{BASE}:")) {
        return None;
    }
    let inputs_of = if packages { packages_inputs } else { inputs_of };
    if let Some(repos) = labels.get(images::REPO_LABEL) {
        let known = crate::repos::known();
        if !repos
            .split_whitespace()
            .all(|key| known.iter().any(|r| r.key() == key))
        {
            return None;
        }
        let trees: Vec<&str> = labels
            .get(images::REPO_FEATURE_LABEL)?
            .split_whitespace()
            .collect();
        let specs: Vec<String> = labels
            .get(FEATURES_LABEL)?
            .split_whitespace()
            .map(String::from)
            .collect();
        return features::resolve(&specs)
            .and_then(|f| inputs_of(&f, &trees))
            .ok();
    }
    let Some(specs) = labels.get(FEATURES_LABEL) else {
        return if tag == images::tag(BASE) {
            images::base_inputs().ok()
        } else {
            None
        };
    };
    let specs: Vec<String> = specs.split_whitespace().map(String::from).collect();
    features::resolve(&specs)
        .and_then(|f| inputs_of(&f, &[]))
        .ok()
}

/// What a build says, passed on as it comes to stderr, and to a log of the build's own (log::build),
/// each line after how long the build had taken when the line began: "[12.3s] ".
struct Progress {
    began: Instant,
    /// Whether what's said next begins a line.
    fresh: bool,
    log: Option<File>,
}

impl Progress {
    /// Of a build of `tag`, which is starting.
    fn new(tag: &str) -> Progress {
        crate::progress::leave();
        // Never fails a build: one without is as good.
        let mut log = crate::log::build().ok();
        if let Some((log, path)) = &mut log {
            let _ = writeln!(log, "Building {tag}");
            crate::log::write("images", &format!("{tag}'s build is in {}", path.display()));
        }
        Progress {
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
        let _ = std::io::stderr().write_all(&stamped);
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
    use std::fs;
    use std::time::{Duration, Instant};

    use serde_json::json;

    use bottle_formats::image::Image;

    use super::{FEATURES_LABEL, INPUTS_LABEL, current, expected_inputs, inputs_of, stamped};
    use crate::features::{self, TEST_DIR};
    use crate::images;
    use crate::repos::Repo;
    use crate::tempdir::{Dir, isolated};

    /// Labels as a build with `features` and a repo's feature (`repo`, `tree`) leaves them.
    fn labels(features: &str, repo: &str, tree: &str) -> BTreeMap<String, String> {
        let specs: Vec<String> = features.split_whitespace().map(String::from).collect();
        let resolved = features::resolve(&specs).unwrap();
        BTreeMap::from([
            (FEATURES_LABEL.into(), features.into()),
            (images::REPO_LABEL.into(), repo.into()),
            (images::REPO_FEATURE_LABEL.into(), tree.into()),
            (
                INPUTS_LABEL.into(),
                inputs_of(&resolved, &tree.split(' ').collect::<Vec<_>>()).unwrap(),
            ),
        ])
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
    fn the_current_image_is_the_last_from_its_inputs_on_what_its_on() {
        let image = |name: &str, inputs: &str, below: &str| Image {
            name: name.into(),
            tag: "t".into(),
            disks: vec![below.into(), name.into()],
            labels: BTreeMap::from([(INPUTS_LABEL.into(), inputs.into())]),
            ..Image::default()
        };
        let on = |name: &str| Image {
            disks: vec![name.into()],
            ..Image::default()
        };
        // Its inputs changed, then changed back: made again it would be `b`, which is there.
        let there = [
            image("a", "x", "p"),
            image("b", "x", "q"),
            image("c", "y", "q"),
        ];
        let is = |inputs, below: Option<&Image>| {
            current(&there, "t", inputs, below).map(|i| i.name.as_str())
        };
        assert_eq!(is("x", None), Some("b"));
        assert_eq!(is("x", Some(&on("p"))), Some("a"));
        assert_eq!(is("y", None), Some("c"));
        assert_eq!(is("z", None), None);
        assert_eq!(is("y", Some(&on("p"))), None);
    }

    #[test]
    fn a_repos_image_is_kept_while_its_repo_is_known_and_its_features_unchanged() {
        let _env = isolated();
        let shipped = Dir::new();
        TEST_DIR.with(|d| *d.borrow_mut() = Some(shipped.path().to_path_buf()));
        for id in ["base", "cc"] {
            let dir = shipped.path().join(id);
            fs::create_dir_all(&dir).unwrap();
            let spec = json!({"id": id, "version": "1.0.0"});
            fs::write(dir.join("devcontainer-feature.json"), spec.to_string()).unwrap();
            fs::write(dir.join("install.sh"), "#!/bin/sh\n").unwrap();
        }
        let checkout = Dir::new();
        let repo = Repo::new("r", checkout.path());
        repo.remember().unwrap();
        let tag = images::image_tag(
            &features::resolve(&["cc".to_string()]).unwrap(),
            &[&repo.key()],
        );

        // Kept: whatever its repo's feature is now, it's the one it was built with that counts.
        let built = labels("cc", &repo.key(), "a1b2");
        assert_eq!(
            expected_inputs(&tag, &built),
            built.get(INPUTS_LABEL).cloned()
        );

        // Stale: a feature bottle ships changed under it.
        fs::write(
            shipped.path().join("cc/install.sh"),
            "#!/bin/sh\necho changed\n",
        )
        .unwrap();
        assert_ne!(
            expected_inputs(&tag, &built),
            built.get(INPUTS_LABEL).cloned()
        );

        // Gone: a repo bottle doesn't know.
        let unknown = labels("cc", "elsewhere-0000", "a1b2");
        assert_eq!(expected_inputs(&tag, &unknown), None);

        // As it is for each of more than one.
        let two = Dir::new();
        let other = Repo::new("s", two.path());
        let both = labels(
            "cc",
            &format!("{} {}", repo.key(), other.key()),
            "a1b2 c3d4",
        );
        assert_eq!(expected_inputs(&tag, &both), None);
        other.remember().unwrap();
        assert_eq!(
            expected_inputs(&tag, &both),
            both.get(INPUTS_LABEL).cloned()
        );
        assert_ne!(both.get(INPUTS_LABEL), built.get(INPUTS_LABEL));
        TEST_DIR.with(|d| *d.borrow_mut() = None);
    }
}
