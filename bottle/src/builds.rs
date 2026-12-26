//! Bottle images, built: Debian, then the base feature (the bottle contract), then a bottle's
//! features (images.rs works out what to build; this builds it, with bottle-vm, where a bottle is
//! made).
//!
//! An image is stages: ext4 disks, each what one build wrote on top of the stages below it, stacked
//! by overlayfs when a machine boots (see bottle-vm's build). Machines on the same stages share
//! them, and the host's cache of them: every bottle's image is Debian's stage, base's on it, its
//! features' packages on that, and the rest of its features on them.
//!
//! Before a bottle is made, its image's apt repositories are asked whether they have newer packages
//! than it has (updates.rs). If so, apt updates the packages' stage, in a copy that takes its tag's
//! place, and the stage on it is built again.
//!
//! A build is a recipe on a registry's image (pull: its reference) or on one of bottle's built here
//! (from: its tag): steps run in a VM, a directory of this repo mounted read-only where they run,
//! nothing of it copied in.
//!
//! Built images are bottle-vm's, in its store where it runs (here, or a runner), by their tags
//! (`bottle-vm images`); labels are the stage's. A stage's name is a hash of what it was built
//! from, so rebuilding a tag never replaces a stage a machine was made from; `bottle-vm gc` deletes
//! those nothing uses, keeping every tagged image and every machine's stages whatever its state.
//! bottle names tags, and nothing of bottle-vm's store itself.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use bottle_formats::listing::Image;
use bottle_formats::policy::Policy;
use bottle_formats::recipe::Recipe;

use crate::bottle_vm::{Cli, images_cli};
use crate::features::BASE;
use crate::features::repo::RepoFeature;
use crate::features::{self, Feature};
use crate::images::{self, REPOSITORY};
use crate::runners::Runner;
use crate::updates;

/// Every image bottle builds records a hash of what it was built from. An image whose inputs have
/// changed since is stale: it's rebuilt when next needed, and deleted once no machine uses it.
const INPUTS_LABEL: &str = "bottle.inputs";
const FEATURES_LABEL: &str = "bottle.features";
/// Where a build's directory is in its VM: on /run's tmpfs, so nothing of it is on the stage.
const MOUNT: &str = "/run/bottle-build";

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

/// Build the base image with the features in `specs`, and those of `repos`, in order, on
/// `runner`, and what's under it, if missing or stale there, or if its packages are out of date;
/// return its tag.
pub fn ensure_built(
    specs: &[String],
    repos: &[RepoFeature],
    runner: &Runner,
) -> Result<String, String> {
    let features = features::resolve(specs)?;
    let words = |of: fn(&RepoFeature) -> &str| repos.iter().map(of).collect::<Vec<_>>();
    let (keys, trees) = (words(|r| &r.repo), words(|r| &r.tree));
    let tag = images::image_tag(&features, &keys);
    let mut built = ensure_base(runner)?;
    if features.is_empty() && repos.is_empty() {
        // Fresh, if it was just built.
        built = built || update(&tag, &features, runner)?;
    } else {
        let packages = images::packages_tag(&features, &keys);
        let inputs = packages_inputs(&features, &trees)?;
        if !is_current(&packages, &inputs, &runner.cli)? {
            build_with(&packages, &inputs, repos, runner, |repos| {
                images::packages_with(&features, repos)
            })?;
            built = true;
        } else {
            built = update(&packages, &features, runner)? || built;
        }
        let inputs = inputs_of(&features, &trees)?;
        if !is_current(&tag, &inputs, &runner.cli)? || !is_on(&tag, &packages, &runner.cli)? {
            build_with(&tag, &inputs, repos, runner, |repos| {
                images::image_with(&features, repos)
            })?;
            built = true;
        }
    }
    if built {
        for name in remove_stale(runner)? {
            crate::log::say!("images", "Removed stale image {name}");
        }
    }
    Ok(tag)
}

/// Build `tag` from the recipe `recipe` makes of the repos' features, each extracted.
fn build_with(
    tag: &str,
    inputs: &str,
    repos: &[RepoFeature],
    runner: &Runner,
    recipe: impl FnOnce(&[(Feature, &RepoFeature)]) -> Result<Recipe, String>,
) -> Result<(), String> {
    crate::log::say!("images", "Building {tag}{}...", place(runner));
    if repos.is_empty() {
        build_recipe(&features::dir(), tag, inputs, &recipe(&[])?, &runner.cli)?;
        return Ok(());
    }
    // The features bottle ships and the repos', in one directory to mount.
    let context = Staged::new()?;
    copy_into(&features::dir(), context.path())?;
    let mut theirs = Vec::new();
    for (n, found) in repos.iter().enumerate() {
        let id = features::repo::id(n);
        features::repo::free(&features::dir(), &id)?;
        theirs.push((found.extract(context.path(), &id)?, found));
    }
    build_recipe(context.path(), tag, inputs, &recipe(&theirs)?, &runner.cli)?;
    Ok(())
}

/// Bring the packages of `tag` (base's image, or the packages of `features`) up to date on `runner`,
/// if its repositories have newer ones than it has: whether they did. If one can't be asked, that's
/// said, and what the image has from it is what there is.
fn update(tag: &str, features: &[Feature], runner: &Runner) -> Result<bool, String> {
    let labels = built_labels(tag, &runner.cli)?.unwrap_or_default();
    let label = |name: &str| labels.get(name).map(String::as_str).unwrap_or_default();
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
        return Ok(false);
    }
    let said: Vec<String> = found
        .updates
        .iter()
        .map(|u| format!("{} {} to {}", u.name, u.from, u.to))
        .collect();
    crate::log::say!(
        "images",
        "Updating {tag}{}: {}...",
        place(runner),
        said.join(", ")
    );
    let tried: Vec<String> = found.updates.iter().map(updates::Update::tried).collect();
    let recipe = images::update(tag, features, &tried.join(" "));
    build_recipe(
        &features::dir(),
        tag,
        label(INPUTS_LABEL),
        &recipe,
        &runner.cli,
    )?;
    Ok(true)
}

/// Whether the image `tag` is built on `below` as it is now, not as it was before an update.
fn is_on(tag: &str, below: &str, cli: &Cli) -> Result<bool, String> {
    let images = images_of(cli)?;
    let disks = |tag: &str| {
        let image = images.iter().find(|i| i.tag == tag);
        image.map(|i| i.disks.as_slice()).unwrap_or_default()
    };
    Ok(match disks(tag) {
        [under @ .., _] => !under.is_empty() && under == disks(below),
        [] => false,
    })
}

fn place(runner: &Runner) -> String {
    if runner.name == crate::runners::LOCAL {
        String::new()
    } else {
        format!(" on runner {}", runner.name)
    }
}

/// The base image built on `runner` if it's missing or stale there; whether it was.
fn ensure_base(runner: &Runner) -> Result<bool, String> {
    let tag = images::tag(BASE);
    let inputs = images::base_inputs()?;
    if is_current(&tag, &inputs, &runner.cli)? {
        return Ok(false);
    }
    crate::log::say!("images", "Building {tag}{}...", place(runner));
    let recipe = images::base()?;
    build_recipe(&features::dir(), &tag, &inputs, &recipe, &runner.cli)?;
    Ok(true)
}

/// Forget bottle's images on `runner` whose inputs have changed since they were built; delete
/// stages nothing there uses.
pub fn remove_stale(runner: &Runner) -> Result<Vec<String>, String> {
    let mut removed = Vec::new();
    for (tag, labels) in built(&runner.cli)? {
        if labels.get(INPUTS_LABEL) != expected_inputs(&tag, &labels).as_ref() {
            forget(&tag, &runner.cli)?;
            removed.push(tag);
        }
    }
    images_cli(&runner.cli, &["gc"])?;
    Ok(removed)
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

/// Whether `image` is built where `cli` runs bottle-vm from what it's built from now.
fn is_current(image: &str, expected: &str, cli: &Cli) -> Result<bool, String> {
    Ok(built_labels(image, cli)?
        .is_some_and(|labels| labels.get(INPUTS_LABEL).map(String::as_str) == Some(expected)))
}

/// Build `recipe` into `image`, `context` mounted at its working directory (MOUNT): a stage, in a VM
/// of bottle-vm's; return its disk.
///
/// The build reaches the public network, with none of the features' credentials, every feature's
/// apt repositories kept (images::build_cached), and a step asking for BOTTLE_BUILD_CA gets, from
/// bottle-vm, the CA they're answered behind. `inputs` is the hash of what the image is built from,
/// recorded as a label. Built where `cli` runs bottle-vm: here, or on a runner, the context sent
/// there with the recipe.
fn build_recipe(
    context: &Path,
    image: &str,
    inputs: &str,
    recipe: &Recipe,
    cli: &Cli,
) -> Result<PathBuf, String> {
    match (
        &recipe.pull,
        recipe.from.as_ref().or(recipe.update.as_ref()),
    ) {
        (Some(pull), _) => crate::log::say!("images", "Pulling {pull}..."),
        (None, from) => {
            let from = from.map(String::as_str).unwrap_or_default();
            if built_labels(from, cli)?.is_none() {
                return Err(format!("{from} isn't built"));
            }
        }
    }
    let mut made = recipe.clone();
    made.labels.insert(INPUTS_LABEL.into(), inputs.into());
    // The public network, with none of its features' credentials, nothing routed to bottle serve;
    // apt repositories kept.
    let network = Policy {
        cache: images::build_cached()?,
        ..Policy::default()
    };
    // Its progress on stderr; the disk of the stage it made, the last line of its stdout.
    let result = cli.build(&made, &network, context, MOUNT, image)?;
    let stdout = String::from_utf8_lossy(&result.stdout);
    match stdout.split_whitespace().last() {
        Some(disk) if result.status.success() => Ok(PathBuf::from(disk)),
        _ => Err("bottle-vm image build failed".into()),
    }
}

/// bottle-vm's images: each tag, its stage, disks and labels.
fn images_of(cli: &Cli) -> Result<Vec<Image>, String> {
    let listed = images_cli(cli, &["images", "--json"])?;
    serde_json::from_str(&listed).map_err(|e| format!("bottle-vm images: {e}"))
}

/// The labels `image` was last built with, or None if it's not built.
fn built_labels(image: &str, cli: &Cli) -> Result<Option<BTreeMap<String, String>>, String> {
    Ok(images_of(cli)?
        .into_iter()
        .find(|i| i.tag == image && !i.disks.is_empty())
        .map(|i| i.labels))
}

/// Every built tag, with its labels.
fn built(cli: &Cli) -> Result<BTreeMap<String, BTreeMap<String, String>>, String> {
    Ok(images_of(cli)?
        .into_iter()
        .map(|i| (i.tag, i.labels))
        .collect())
}

/// Untag `image`; its stages go once nothing uses them (gc).
fn forget(image: &str, cli: &Cli) -> Result<(), String> {
    if images_of(cli)?.iter().any(|i| i.tag == image) {
        images_cli(cli, &["image", "rm", image])?;
    }
    Ok(())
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
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Staged(path))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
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

    use serde_json::json;

    use super::{FEATURES_LABEL, INPUTS_LABEL, expected_inputs, inputs_of};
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
