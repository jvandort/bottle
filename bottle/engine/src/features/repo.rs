//! A repo's own feature: `.bottle/feature` in a repo a bottle is for, beside the features bottle
//! ships, for what that repo alone needs, such as bottle's own build's cross compilers. A bottle
//! for more than one repo has each one's.
//!
//! It's read from the commit the bottle's checkout of it starts at, so it always matches what the
//! bottle has checked out, and an edit doesn't change an image until it's committed. Every bottle
//! made for the repo gets it, without its spec saying so.
//!
//! Only what's needed of the format is supported, and anything else is an error:
//!
//!   dependsOn                     features bottle ships, with options, e.g.
//!                                 {"rust": {"targets": "x86_64-unknown-linux-musl"}}; merged into
//!                                 the spec's own, option by option (see merge)
//!   customizations.bottle.apt     packages and architectures, from Debian's repositories
//!   name, description             metadata
//!
//! and, as any feature, an install.sh if it needs one. A dependency can't be a feature with
//! credentials, or depend on one: a repo doesn't get to send someone's tokens to its bottles. Those
//! are the spec's to grant.
//!
//! Its id is `repo`, and a second one's `repo-2` (see id), which no feature bottle ships may have
//! (see free).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;

use crate::quoted;

use super::feature::{Apt, Feature};
use super::names::unsupported;
use super::resolve::parse_spec;
use super::sections::apt;
use super::{BASE, Result, load, resolve};

/// The repo feature's id.
pub const ID: &str = "repo";
/// The id of an image's `n`th repo feature, from 0: `repo`, `repo-2`. Which repo's it is doesn't
/// say so, so an image with one is the same whether that repo is a thread's own or another.
pub fn id(n: usize) -> String {
    match n {
        0 => ID.into(),
        _ => format!("{ID}-{}", n + 1),
    }
}

/// Where a repo keeps it.
pub const DIR: &str = ".bottle/feature";

const KEYS: [&str; 4] = ["name", "description", "dependsOn", "customizations"];

/// A repo's feature, as it is at a commit: enough to say what a bottle gets, before any of its
/// files are needed.
#[derive(Debug, Clone, PartialEq)]
pub struct RepoFeature {
    /// The repo's key, as bottle names it (repos::Repo::key).
    pub repo: String,
    /// The repo, on this machine.
    pub path: PathBuf,
    pub commit: String,
    /// git's id for the feature's directory at `commit`: its contents, names, and modes.
    pub tree: String,
    /// The features it depends on, as specs in their canonical form.
    pub requires: Vec<String>,
    apt: Apt,
}

/// The feature in `path`'s repo (named `repo`) at `commit`, if it has one.
pub fn find(repo: &str, path: &Path, commit: &str) -> Result<Option<RepoFeature>> {
    let at = format!("{commit}:{DIR}");
    // `<commit>:<path>^{tree}` would read `^{tree}` as part of the path, so its type is asked
    // apart.
    let Ok(tree) = git(path, &["rev-parse", "--verify", "-q", &at]) else {
        return Ok(None);
    };
    if git(path, &["cat-file", "-t", &tree]).as_deref() != Ok("tree") {
        return Err(format!("{DIR} at {}: must be a directory", short(commit)));
    }
    let place = format!("{DIR}/devcontainer-feature.json at {}", short(commit));
    let text = git(path, &["show", &format!("{at}/devcontainer-feature.json")])
        .map_err(|_| format!("{place}: missing"))?;
    let (requires, apt) = parse(&text).map_err(|e| format!("{place}: {e}"))?;
    Ok(Some(RepoFeature {
        repo: repo.into(),
        path: path.into(),
        commit: commit.into(),
        tree,
        requires,
        apt,
    }))
}

/// What a definition says: its dependencies, as specs, and what it installs with apt.
fn parse(text: &str) -> Result<(Vec<String>, Apt)> {
    let spec: Value = serde_json::from_str(text).map_err(|e| format!("invalid JSON: {e}"))?;
    let Some(spec) = spec.as_object() else {
        return Err("must be a JSON object".into());
    };
    let extra = unsupported(spec, &KEYS);
    if !extra.is_empty() {
        return Err(format!(
            "unsupported: {} (a repo's feature supports: {})",
            extra.join(", "),
            KEYS.join(", ")
        ));
    }
    let requires = match spec.get("dependsOn") {
        None => vec![],
        Some(d) => depends_on(d)?,
    };
    let apt = match spec.get("customizations") {
        None => Apt::default(),
        Some(c) => customizations(c)?,
    };
    Ok((requires, apt))
}

/// Each dependency as a spec, its options checked, and none with credentials, or depending on one.
fn depends_on(depends_on: &Value) -> Result<Vec<String>> {
    let Some(depends_on) = depends_on.as_object() else {
        return Err("dependsOn must be an object".into());
    };
    let mut specs = Vec::new();
    for (id, options) in depends_on {
        if id == BASE || id == ID {
            return Err(format!("dependsOn: {} isn't one to depend on", quoted(id)));
        }
        let Some(options) = options.as_object() else {
            return Err(format!("dependsOn {}: must be an object", quoted(id)));
        };
        let mut settings = Vec::new();
        for (name, value) in options {
            let value = match value {
                Value::String(s) => s.clone(),
                Value::Bool(b) => b.to_string(),
                _ => {
                    return Err(format!(
                        "dependsOn {}: option {} must be a string or a boolean",
                        quoted(id),
                        quoted(name)
                    ));
                }
            };
            settings.push((name.clone(), value));
        }
        let spec = load(id)
            .and_then(|f| f.configured(&settings))
            .map_err(|e| format!("dependsOn: {e}"))?
            .spec();
        for feature in resolve(std::slice::from_ref(&spec))? {
            if !feature.credentials.is_empty() {
                return Err(format!(
                    "dependsOn {}: {} has credentials, which a repo's feature can't ask for. \
                     Add it to the spec (bottle configure --feature {}).",
                    quoted(id),
                    feature.id,
                    feature.id
                ));
            }
        }
        specs.push(spec);
    }
    Ok(specs)
}

/// What it installs with apt: packages and architectures, and no repositories.
fn customizations(customizations: &Value) -> Result<Apt> {
    let outer = |v: &Value, key: &str, place: &str| -> Result<Option<Value>> {
        let Some(object) = v.as_object() else {
            return Err(format!("{place} must be an object"));
        };
        let extra = unsupported(object, &[key]);
        if !extra.is_empty() {
            return Err(format!("{place}: unsupported: {}", extra.join(", ")));
        }
        Ok(object.get(key).cloned())
    };
    let Some(bottle) = outer(customizations, "bottle", "customizations")? else {
        return Ok(Apt::default());
    };
    let Some(spec) = outer(&bottle, "apt", "customizations.bottle")? else {
        return Ok(Apt::default());
    };
    if spec.get("repositories").is_some() {
        return Err("customizations.bottle.apt: unsupported: repositories".into());
    }
    apt(&spec, &BTreeMap::new())
}

impl RepoFeature {
    /// The feature to install, called `id`, its files taken from the commit into `dir`/`id`.
    pub fn extract(&self, dir: &Path, id: &str) -> Result<Feature> {
        let into = dir.join(id);
        std::fs::create_dir_all(&into).map_err(|e| format!("{}: {e}", into.display()))?;
        let archive = Command::new("git")
            .args(["-C"])
            .arg(&self.path)
            .args(["archive", "--format=tar", &self.tree])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("git archive: {e}"))?;
        let tar = Command::new("tar")
            .args(["-x", "-C"])
            .arg(&into)
            .stdin(archive.stdout.ok_or("git archive: no output")?)
            .output()
            .map_err(|e| format!("tar: {e}"))?;
        if !tar.status.success() {
            return Err(format!(
                "extracting {DIR} at {}: {}",
                short(&self.commit),
                String::from_utf8_lossy(&tar.stderr).trim()
            ));
        }
        Ok(Feature {
            id: id.into(),
            version: String::new(),
            path: into,
            options: BTreeMap::new(),
            container_env: BTreeMap::new(),
            depends_on: self
                .requires
                .iter()
                .map(|spec| parse_spec(spec).map(|(id, _)| id))
                .collect::<Result<_>>()?,
            installs_after: vec![],
            credentials: vec![],
            cache: None,
            build_cache: vec![],
            apt: self.apt.clone(),
            agent: None,
            required_options: vec![],
            context: String::new(),
            overrides: BTreeMap::new(),
        })
    }
}

/// `specs`, the features a bottle has, with a repo feature's dependencies: each one the spec has, its options
/// with the dependency's added; each one it hasn't, as the dependency gives it. An option both set,
/// to different values, is an error: neither knows the other needs it.
pub fn merge(specs: &[String], requires: &[String]) -> Result<Vec<String>> {
    let mut merged: Vec<(String, BTreeMap<String, String>)> = Vec::new();
    for spec in specs {
        let (id, settings) = parse_spec(spec)?;
        merged.push((id, settings.into_iter().collect()));
    }
    for spec in requires {
        let (id, settings) = parse_spec(spec)?;
        let Some((_, mine)) = merged.iter_mut().find(|(i, _)| *i == id) else {
            merged.push((id, settings.into_iter().collect()));
            continue;
        };
        for (name, value) in settings {
            match mine.get(&name) {
                Some(given) if *given != value => {
                    return Err(format!(
                        "{DIR} needs {id} with {name}={value}, and the bottle has it with {name}={given}"
                    ));
                }
                _ => {
                    mine.insert(name, value);
                }
            }
        }
    }
    merged
        .into_iter()
        .map(|(id, settings)| {
            let settings: Vec<(String, String)> = settings.into_iter().collect();
            Ok(load(&id)?.configured(&settings)?.spec())
        })
        .collect()
}

/// That no feature bottle ships has `id`, a repo feature's, which a build's directory would give
/// both.
pub fn free(shipped: &Path, id: &str) -> Result<()> {
    if shipped.join(id).exists() {
        return Err(format!(
            "{}: {id} is the id of a repo's own feature, which no feature bottle ships may have",
            shipped.join(id).display()
        ));
    }
    Ok(())
}

fn git(repo: &Path, args: &[&str]) -> Result<String> {
    crate::git::git(args, Some(repo))
}

fn short(commit: &str) -> &str {
    commit.get(..12).unwrap_or(commit)
}

#[cfg(test)]
#[path = "repo_tests.rs"]
mod tests;
