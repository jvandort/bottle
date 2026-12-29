//! What builds a bottle's image: Debian, then the base feature (the bottle contract), then what a
//! bottle's features install with apt, all at once, then the rest of them, each a disk that a recipe
//! builds (a Recipe). The rest is each feature's install.sh, run in its own directory, in
//! a copy of the features directory the build is given, then its containerEnv.
//!
//! The packages are a disk of their own so apt can update them where they are (`update`), in a copy
//! of it, when a repository has newer ones, and the scripts then run again on that. It records what's
//! installed, for updates.rs to compare. Every image records what it was built from (its inputs, a hash), so one whose
//! inputs have changed is rebuilt when next needed; builds.rs builds them.
//!
//! What's kept of what bottles download (the HTTP cache bottle-vm keeps): the hosts features name,
//! and every apt repository an image has, its packages, the .deb files under its URI.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use bottle_formats::image;
use bottle_formats::policy::{Cached, HTTP_PORT, HTTPS_PORT};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::features::repo::RepoFeature;
use crate::features::{self, BASE, Feature, Repository};

/// Debian 13 by name: a build takes trixie's latest point release and security fixes.
pub const DEBIAN: &str = "debian:trixie-slim";
/// What a bottle runs when it starts: the base feature's entrypoint, under tini, which sets the
/// bottle up and ends. Nothing stays running: sshd is started per connection, by bottle serve.
pub const ENTRYPOINT: [&str; 4] = [
    "/usr/bin/tini",
    "-s",
    "--",
    "/usr/local/bin/bottle-entrypoint",
];
pub const CMD: [&str; 1] = ["true"];
/// What the images of features' packages are called, in REPOSITORY.
pub const PACKAGES: &str = "packages";
/// What bottle's images are called.
pub const REPOSITORY: &str = "localhost/bottle";
/// Where a build's directory is in its VM.
pub const MOUNT: &str = "/run/bottle-build";
/// Before the features' install.sh, puts the certificate of the build's machine's caching CA (given at
/// /run/bottle/ca.crt as it boots) in the system store, as a bottle's entrypoint.sh puts its machine's there, so what they download from a host that's cached is
/// answered from the cache. The CA's name constraint keeps it to those hosts.
/// update-ca-certificates says what it did only when it fails: its rehash warns of the bundle on
/// every run.
const TRUST_BUILD_CA: &str = r#"set -eu
if [ -f /run/bottle/ca.crt ] && [ -x /usr/sbin/update-ca-certificates ]; then
  echo "Trusting the build's download cache"
  cp /run/bottle/ca.crt /usr/local/share/ca-certificates/bottle-build-cache.crt
  said=$(update-ca-certificates 2>&1) || { printf '%s\n' "$said" >&2; exit 1; }
fi
"#;
/// After them all, takes it out again, so it's in no image: a build that failed before makes none.
/// Once, not around each: the two take 0.6 seconds.
const DISTRUST_BUILD_CA: &str = r#"set -eu
trusted=/usr/local/share/ca-certificates/bottle-build-cache.crt
if [ -e "$trusted" ]; then
  echo "No longer trusting the build's download cache"
  rm "$trusted"
  said=$(update-ca-certificates --fresh 2>&1) || { printf '%s\n' "$said" >&2; exit 1; }
fi
"#;
/// What runs a feature's install.sh ($1 and on), saying whose ($0) it is.
const INSTALLING: &str = r#"echo "Installing feature $0"; exec "$@""#;
/// The label every image has its packages in, as dpkg-query lists them (see `record`).
pub const PACKAGES_LABEL: &str = "bottle.packages";
/// The label an image that was updated has what for in (updates::Update::tried).
pub const TRIED_LABEL: &str = "bottle.updates-tried";
/// Who the container's user is, as a feature's install.sh is told.
const REMOTE_USER: &str = "genie";

type Result<T> = std::result::Result<T, String>;

/// What builds one of an image's disks: what it's on, its steps, and labels it's given.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Recipe {
    pub on: On,
    pub steps: Vec<Step>,
    pub labels: BTreeMap<String, String>,
}

/// What a disk is built on.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum On {
    /// A registry's image, pulled onto a disk of its own first.
    Pull(String),
    /// A disk, by its name: the new one is on it.
    Disk(String),
    /// A disk, by its name, to update: the steps run on a copy of it, on the same disk.
    Update(String),
}

/// One thing a build does. Env sets variables for the steps after it, and for every machine on the
/// image, which bottle gives them as it makes one.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(untagged)]
pub enum Step {
    Run {
        run: Vec<String>,
        env: BTreeMap<String, String>,
        cwd: Option<String>,
    },
    Env {
        env: BTreeMap<String, String>,
    },
    Label {
        label: String,
        run: Vec<String>,
    },
}

/// `steps` as bottle-runner runs them, each with `env` and what the Env steps before it set, under
/// its own; and that environment after them all.
pub fn wire(
    steps: &[Step],
    mut env: BTreeMap<String, String>,
) -> (Vec<image::Step>, BTreeMap<String, String>) {
    let mut wired = Vec::new();
    for step in steps {
        match step {
            Step::Env { env: set } => env.extend(set.clone()),
            Step::Run { run, env: own, cwd } => {
                let mut all = env.clone();
                all.extend(own.clone());
                wired.push(image::Step::Run {
                    run: run.clone(),
                    env: all,
                    cwd: cwd.clone(),
                });
            }
            Step::Label { label, run } => wired.push(image::Step::Label {
                label: label.clone(),
                run: run.clone(),
                env: env.clone(),
            }),
        }
    }
    (wired, env)
}

/// What a bottle runs as it starts: ENTRYPOINT, then CMD.
pub fn run() -> Vec<String> {
    ENTRYPOINT
        .iter()
        .chain(&CMD)
        .map(|s| s.to_string())
        .collect()
}

pub fn tag(name: &str) -> String {
    format!("{REPOSITORY}/{name}:latest")
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A hash of every file under `path`: names, contents and whether each is executable, in order.
pub fn tree_hash(path: &Path) -> Result<String> {
    fn walk(dir: &Path, files: &mut Vec<PathBuf>) -> std::io::Result<()> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                walk(&path, files)?;
            } else if path.is_file() {
                files.push(path);
            }
        }
        Ok(())
    }
    let mut files = Vec::new();
    if path.is_dir() {
        walk(path, &mut files).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    files.sort();
    let mut digest = Sha256::new();
    for file in &files {
        let mode = fs::metadata(file)
            .map_err(|e| e.to_string())?
            .permissions()
            .mode()
            & 0o111;
        let name = file.strip_prefix(path).unwrap().to_string_lossy();
        digest.update(format!("{name}\0{mode:o}\0").as_bytes());
        digest.update(Sha256::digest(fs::read(file).map_err(|e| e.to_string())?));
    }
    Ok(hex(&digest.finalize()))
}

/// How to run `script`, in its directory: by its #! line, so it needn't be executable.
fn interpreter(script: &Path) -> Result<Vec<String>> {
    let text = fs::read_to_string(script).map_err(|e| format!("{}: {e}", script.display()))?;
    let first = text.split('\n').next().unwrap_or_default();
    let mut run: Vec<String> = match first.strip_prefix("#!") {
        Some(line) => line.split_whitespace().map(String::from).collect(),
        None => vec!["/bin/sh".into()],
    };
    run.push(format!(
        "./{}",
        script.file_name().unwrap().to_string_lossy()
    ));
    Ok(run)
}

/// The tag of the base image with `features`: the same features and options always get the same
/// tag, a feature with options set its id and a short hash of its spec. With `repos`, the keys of
/// the repos whose features it has as well, one image for those repos with these features, which a
/// change to a repo's feature rebuilds in place.
pub fn image_tag(features: &[Feature], repos: &[&str]) -> String {
    if features.is_empty() && repos.is_empty() {
        return tag(BASE);
    }
    let mut parts: Vec<String> = features
        .iter()
        .map(|f| {
            if f.overrides.is_empty() {
                f.id.clone()
            } else {
                format!(
                    "{}-{}",
                    f.id,
                    &hex(&Sha256::digest(f.spec().as_bytes()))[..8]
                )
            }
        })
        .collect();
    parts.sort();
    for repo in repos {
        let name: String = repo
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        parts.push(format!("{}-{name}", features::repo::ID));
    }
    format!("{REPOSITORY}/{BASE}:with-{}", parts.join("."))
}

/// The tag of the packages of the image `image_tag` names, for a bottle with features: the image
/// it's built on.
pub fn packages_tag(features: &[Feature], repos: &[&str]) -> String {
    let image = image_tag(features, repos);
    let name = image.rsplit_once(':').map_or("", |(_, name)| name);
    format!("{REPOSITORY}/{PACKAGES}:{name}")
}

/// The hashes of what images are built from, each file and directory read once: for as long as
/// what's under them can be taken not to change, as for one command.
#[derive(Default)]
pub struct Hashes {
    base: std::cell::OnceCell<String>,
    /// tree_hash's, and those of single files (a repository's key), by path.
    trees: std::cell::RefCell<BTreeMap<PathBuf, String>>,
    files: std::cell::RefCell<BTreeMap<PathBuf, Vec<u8>>>,
}

impl Hashes {
    fn tree(&self, path: &Path) -> Result<String> {
        if let Some(hash) = self.trees.borrow().get(path) {
            return Ok(hash.clone());
        }
        let hash = tree_hash(path)?;
        self.trees.borrow_mut().insert(path.into(), hash.clone());
        Ok(hash)
    }

    fn file(&self, path: &Path) -> Result<Vec<u8>> {
        if let Some(hash) = self.files.borrow().get(path) {
            return Ok(hash.clone());
        }
        let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let hash = Sha256::digest(bytes).to_vec();
        self.files.borrow_mut().insert(path.into(), hash.clone());
        Ok(hash)
    }

    /// What the base image is built from: Debian's reference, what it runs, the base feature's
    /// directory, and how its packages are installed.
    pub fn base_inputs(&self) -> Result<String> {
        if let Some(base) = self.base.get() {
            return Ok(base.clone());
        }
        let mut digest = Sha256::new();
        digest.update(json!([DEBIAN, ENTRYPOINT, CMD]).to_string().as_bytes());
        digest.update(self.tree(&features::dir().join(BASE))?.as_bytes());
        // Which packages, its directory says.
        digest.update(install_script(&[], &[], &[]).as_bytes());
        Ok(self.base.get_or_init(|| hex(&digest.finalize())).clone())
    }

    /// What the base image with `features` is built from: base's inputs, and each feature's
    /// directory and options.
    pub fn inputs_hash(&self, features: &[Feature]) -> Result<String> {
        let mut digest = Sha256::new();
        digest.update(self.base_inputs()?.as_bytes());
        for f in features {
            digest.update(format!("\0{}\0{}", f.spec(), self.tree(&f.path)?).as_bytes());
        }
        Ok(hex(&digest.finalize()))
    }

    /// What the packages of `features` are built from: base's inputs, and what's installed how, with
    /// the repositories' keys. Not the features' directories, so an install.sh that changes changes
    /// nothing here.
    pub fn packages_hash(&self, features: &[Feature]) -> Result<String> {
        let mut digest = Sha256::new();
        digest.update(self.base_inputs()?.as_bytes());
        digest.update(packages_script(features)?.as_bytes());
        for (f, r) in repositories(features) {
            digest.update(self.file(&f.path.join(&r.key))?);
        }
        Ok(hex(&digest.finalize()))
    }
}

fn step_env() -> BTreeMap<String, String> {
    BTreeMap::from([
        ("HOME".into(), "/root".into()),
        ("DEBIAN_FRONTEND".into(), "noninteractive".into()),
    ])
}

/// `features`' apt repositories, each with whose it is.
fn repositories(features: &[Feature]) -> Vec<(&Feature, &Repository)> {
    features
        .iter()
        .flat_map(|f| f.apt.repositories.iter().map(move |r| (f, r)))
        .collect()
}

/// What installs what `features` install with apt, together, once everything there is up to date.
fn packages_script(features: &[Feature]) -> Result<String> {
    let repositories: Vec<(String, &Repository)> = repositories(features)
        .into_iter()
        .map(|(f, r)| (format!("{MOUNT}/{}/{}", f.id, r.key), r))
        .collect();
    let mut architectures: Vec<String> = Vec::new();
    for a in features.iter().flat_map(|f| &f.apt.architectures) {
        if !architectures.contains(a) {
            architectures.push(a.clone());
        }
    }
    let mut packages: Vec<String> = Vec::new();
    for f in features {
        for p in f.apt_packages()? {
            if !packages.contains(&p) {
                packages.push(p);
            }
        }
    }
    Ok(install_script(&repositories, &architectures, &packages))
}

/// A step that runs `script`.
fn script(script: &str) -> Step {
    Step::Run {
        run: ["/bin/sh", "-c", script].map(String::from).to_vec(),
        env: step_env(),
        cwd: None,
    }
}

/// Records the packages installed, and at which versions, in the image's PACKAGES_LABEL: "ii", its
/// name, architecture and version a line for each that's installed whole.
fn record() -> Step {
    let format = "${db:Status-Abbrev} ${Package} ${Architecture} ${Version}\\n";
    Step::Label {
        label: PACKAGES_LABEL.into(),
        run: ["dpkg-query", "-W", "-f", format]
            .map(String::from)
            .to_vec(),
    }
}

/// What installs `features` but for what they install with apt, in order: each one's install.sh, in
/// its own directory; then its containerEnv, mirrored to /etc/environment, which is all SSH
/// sessions see.
fn steps(features: &[Feature]) -> Result<Vec<Step>> {
    let mut steps = Vec::new();
    let shell =
        |script: &str| -> Vec<String> { ["/bin/sh", "-c", script].map(String::from).to_vec() };
    let scripts = features.iter().any(|f| f.path.join("install.sh").exists());
    if scripts {
        steps.push(self::script(TRUST_BUILD_CA));
    }
    for f in features {
        let mut env = step_env();
        env.insert("_REMOTE_USER".into(), REMOTE_USER.into());
        env.insert("_REMOTE_USER_HOME".into(), format!("/home/{REMOTE_USER}"));
        env.insert("_CONTAINER_USER".into(), REMOTE_USER.into());
        env.insert(
            "_CONTAINER_USER_HOME".into(),
            format!("/home/{REMOTE_USER}"),
        );
        env.extend(f.option_env());
        // A feature needn't have one, when what it declares is all it needs.
        let script = f.path.join("install.sh");
        if script.exists() {
            let mut run = shell(INSTALLING);
            run.push(f.id.clone());
            run.extend(interpreter(&script)?);
            steps.push(Step::Run {
                run,
                env,
                cwd: Some(format!("{MOUNT}/{}", f.id)),
            });
        }
        if !f.container_env.is_empty() {
            steps.push(Step::Env {
                env: f.container_env.clone(),
            });
            let mirror: Vec<String> = f
                .container_env
                .keys()
                .map(|k| {
                    format!("sed -i '/^{k}=/d' /etc/environment && printf '%s\\n' \"{k}=${k}\" >> /etc/environment")
                })
                .collect();
            steps.push(Step::Run {
                run: vec!["sh".into(), "-c".into(), mirror.join(" && ")],
                env: BTreeMap::new(),
                cwd: None,
            });
        }
    }
    if scripts {
        steps.push(self::script(DISTRUST_BUILD_CA));
    }
    Ok(steps)
}

/// What builds the base image (tagged `tag(BASE)`, built from `base_inputs()`).
pub fn base() -> Result<Recipe> {
    let base = [features::load(BASE)?];
    let mut all = vec![script(&packages_script(&base)?), record()];
    all.extend(steps(&base)?);
    Ok(Recipe {
        on: On::Pull(DEBIAN.into()),
        steps: all,
        labels: BTreeMap::new(),
    })
}

/// What builds the packages of `features`, and of repos' (`repos`, as image_with has them), on `base`,
/// the base image (tagged `packages_tag`, built from `packages_hash`).
pub fn packages_with(
    base: &str,
    features: &[Feature],
    repos: &[(Feature, &RepoFeature)],
) -> Result<Recipe> {
    let all = with_repos(features, repos);
    Ok(Recipe {
        on: On::Disk(base.into()),
        steps: vec![script(&packages_script(&all)?), record()],
        labels: BTreeMap::new(),
    })
}

/// What updates the packages of `image` (by its name: base, or some features' packages), whose
/// features are `features`: a copy of its last disk, where apt brings everything up to date. `tried` is what
/// for, recorded, so what apt holds back isn't tried again until there's a newer one.
pub fn update(image: &str, features: &[Feature], tried: &str) -> Recipe {
    let theirs: Vec<Repository> = repositories(features)
        .into_iter()
        .map(|(_, r)| r.clone())
        .collect();
    Recipe {
        on: On::Update(image.into()),
        steps: vec![script(&update_script(&theirs)), record()],
        labels: BTreeMap::from([(TRIED_LABEL.into(), tried.into())]),
    }
}

/// The apt repositories of an image with `features`: Debian's and theirs.
pub fn apt_repositories(features: &[Feature]) -> Vec<Repository> {
    let mut all = debian();
    for (_, r) in repositories(features) {
        if !all.contains(r) {
            all.push(r.clone());
        }
    }
    all
}

/// What builds the base image with `features` on `packages`, their packages' image (tagged
/// `image_tag(features)`, built from `inputs_hash(features)`). With repos' features (each extracted, and as it was
/// found) installed after the rest, in order.
pub fn image_with(
    packages: &str,
    features: &[Feature],
    repos: &[(Feature, &RepoFeature)],
) -> Result<Recipe> {
    Ok(Recipe {
        on: On::Disk(packages.into()),
        steps: steps(&with_repos(features, repos))?,
        labels: BTreeMap::new(),
    })
}

/// `features`, then the repos'.
fn with_repos(features: &[Feature], repos: &[(Feature, &RepoFeature)]) -> Vec<Feature> {
    let mut all = features.to_vec();
    all.extend(repos.iter().map(|(feature, _)| feature.clone()));
    all
}

// --- apt ------------------------------------------------------------------------

/// Debian's repositories, as debian:trixie-slim's sources have them.
fn debian() -> Vec<Repository> {
    [
        ("http://deb.debian.org/debian", "trixie"),
        ("http://deb.debian.org/debian", "trixie-updates"),
        ("http://deb.debian.org/debian-security", "trixie-security"),
    ]
    .map(|(uri, suite)| Repository {
        uri: uri.into(),
        suite: suite.into(),
        components: vec!["main".into()],
        key: String::new(),
    })
    .to_vec()
}

/// A URI's scheme, host (lowercase, without a port) and path.
fn split(uri: &str) -> (&str, String, &str) {
    let (scheme, rest) = uri.split_once("://").unwrap_or(("", uri));
    let (authority, path) = rest
        .find('/')
        .map_or((rest, ""), |i| (&rest[..i], &rest[i..]));
    let host = authority.rsplit('@').next().unwrap_or_default();
    let host = host.split(':').next().unwrap_or_default().to_lowercase();
    (scheme, host, path)
}

/// The shell that installs `repositories` (each with where its key is in the build), adds
/// `architectures`, brings what's installed up to date, then installs `packages`: each repository's
/// key in /etc/apt/keyrings and its sources signed by it.
fn install_script(
    repositories: &[(String, &Repository)],
    architectures: &[String],
    packages: &[String],
) -> String {
    let mut lines = vec!["set -eu".to_string()];
    for architecture in architectures {
        lines.push(format!("dpkg --add-architecture {architecture}"));
    }
    for (at, r) in repositories {
        let file = Path::new(at).file_name().unwrap().to_string_lossy();
        let keyring = format!("/etc/apt/keyrings/{file}");
        let source = format!(
            "deb [signed-by={keyring}] {} {} {}",
            r.uri,
            r.suite,
            r.components.join(" ")
        );
        lines.push(format!(
            "install -D -m 0644 {} {}",
            crate::shell::quote(at),
            crate::shell::quote(&keyring)
        ));
        lines.push(format!(
            "echo {} >> /etc/apt/sources.list.d/{}.list",
            crate::shell::quote(&source),
            list_name(r)
        ));
    }
    let theirs = repositories.iter().map(|(_, r)| *r);
    lines.extend(up_to_date(theirs, packages));
    lines.join("\n") + "\n"
}

/// The shell that brings an image with `repositories` already in its sources up to date.
fn update_script(repositories: &[Repository]) -> String {
    let mut lines = vec!["set -eu".to_string()];
    lines.extend(up_to_date(repositories.iter(), &[]));
    lines.join("\n") + "\n"
}

/// Where an apt step keeps what isn't the image's. It's in memory, because what's deleted from a
/// disk below still takes room on the host.
const APT_SCRATCH: &str = "/run/bottle-apt";

/// apt runs this just before it runs dpkg, and gives it the paths of the packages to install, a line
/// each (DPkg::Pre-Install-Pkgs, in apt.conf(5)). By then apt has chosen them and checked them. It
/// uncompresses them all at once, where dpkg would do it as it installs them, one by one. Each is
/// still a package that dpkg reads as any other, with the same files in it, and it's put where apt
/// had it, as a link to memory.
///
/// If it can't, it fails, and then apt stops before it installs anything. /run has half of the build
/// VM's memory, so what runs out first is most likely that.
const UNCOMPRESS: &str = r#"#!/bin/sh
set -eu
if [ $# = 0 ]; then
  # The biggest first, since they take the longest.
  xargs -r ls -S | xargs -r -P "$(nproc)" -n 1 "$0" && exit
  echo "The packages couldn't be uncompressed in the build VM's memory. What it has for them:" >&2
  df -h "${0%/*}" >&2
  exit 1
fi
new=$(mktemp "${0%/*}/XXXXXX.deb")
control=$new.control
# The header of a member of an ar file, which is what a package is: its name and size.
member() { printf '%-16s%-12s%-6s%-6s%-8s%-10s`\n' "$1" 0 0 0 100644 "$2"; }
size() { stat -c %s "$1"; }
dpkg-deb --ctrl-tarfile "$1" > "$control"
{
  printf '!<arch>\n'
  member debian-binary 4
  printf '2.0\n'
  member control.tar "$(size "$control")"
  cat "$control"
} > "$new"
rm "$control"
# How big data.tar is isn't known until it's there, so its header is written again after.
start=$(size "$new")
member data.tar 0 >> "$new"
dpkg-deb --fsys-tarfile "$1" >> "$new"
data=$(($(size "$new") - start - 60))
member data.tar "$data" | dd of="$new" bs=1 seek="$start" conv=notrunc status=none
ln -sf "$new" "$1"
"#;

/// The lines that fetch what the repositories have, bring every package up to date, a file the
/// image changed kept, and install `packages`. A build's https repositories (of `repositories`) are
/// answered from bottle-vm's cache, behind its machine's CA, which apt trusts for their hosts alone, from
/// a file that isn't in the image.
fn up_to_date<'a>(
    repositories: impl Iterator<Item = &'a Repository>,
    packages: &[String],
) -> Vec<String> {
    let mut https: Vec<String> = repositories
        .filter(|r| split(&r.uri).0 == "https")
        .map(|r| split(&r.uri).1)
        .collect();
    https.sort();
    https.dedup();
    // Debian's image has apt keep its lists compressed and no cache of them, for a smaller image.
    // They're in memory here, so it needn't read them again and again. What it runs before dpkg
    // doesn't get these options, and is 1.5 seconds quicker for finding none in /var/lib/apt/lists.
    let mut lines = vec![
        format!("scratch={APT_SCRATCH}"),
        "mkdir -p \"$scratch/lists\"".into(),
        format!("cat > \"$scratch/uncompress\" <<'END'\n{UNCOMPRESS}END"),
        "chmod +x \"$scratch/uncompress\"".into(),
        "options=\"-o Dir::State::lists=$scratch/lists -o Acquire::GzipIndexes=false\"".into(),
        "options=\"$options -o Dir::Cache::pkgcache=$scratch/pkgcache.bin\"".into(),
        "options=\"$options -o Dir::Cache::srcpkgcache=$scratch/srcpkgcache.bin\"".into(),
        "options=\"$options -o DPkg::Pre-Install-Pkgs::=$scratch/uncompress\"".into(),
    ];
    // Beside their machine's CA, if it has one: a build whose network is direct doesn't.
    for host in https {
        lines.push(format!(
            "[ ! -f /run/bottle/ca.crt ] || options=\"$options -o Acquire::https::{host}::CaInfo=/run/bottle/ca.crt\""
        ));
    }
    let packages: String = packages
        .iter()
        .map(|p| format!(" {}", crate::shell::quote(p)))
        .collect();
    lines.extend([
        "# shellcheck disable=SC2086 # word splitting is intended".into(),
        "apt-get $options update".into(),
        // It installs the packages it's given too.
        format!(
            "apt-get $options -o Dpkg::Options::=--force-confold dist-upgrade -y \
             --no-install-recommends{packages}"
        ),
        "rm -rf \"$scratch\" /var/lib/apt/lists/*".into(),
    ]);
    lines
}

/// A repository's sources' file name: its host and path, as a name.
fn list_name(r: &Repository) -> String {
    let (_, host, path) = split(&r.uri);
    // As re.sub(r"[^A-Za-z0-9.-]+", "-", ...): each run of anything else one dash.
    let mut name = String::new();
    let mut run = false;
    for c in format!("{host}{path}").chars() {
        if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
            name.push(c);
            run = false;
        } else if !run {
            name.push('-');
            run = true;
        }
    }
    name.trim_matches('-').to_string()
}

// --- the cache --------------------------------------------------------------------

/// How `repositories`' downloads are kept: their packages, the .deb files under each one's URI, on
/// its scheme's port; one entry a host and port, its repositories' paths together.
fn apt_cached(repositories: &[Repository]) -> Vec<Cached> {
    let mut merged: Vec<(String, u16, Vec<String>)> = Vec::new();
    for r in repositories {
        let (scheme, host, path) = split(&r.uri);
        let port = if scheme == "https" {
            HTTPS_PORT
        } else {
            HTTP_PORT
        };
        let include = format!("{}/*.deb", path.trim_end_matches('/'));
        match merged.iter_mut().find(|(h, p, _)| *h == host && *p == port) {
            Some((_, _, includes)) if includes.contains(&include) => {}
            Some((_, _, includes)) => includes.push(include),
            None => merged.push((host, port, vec![include])),
        }
    }
    merged
        .into_iter()
        .map(|(host, port, include)| Cached {
            host,
            exclude: vec![],
            include,
            ports: vec![port],
            immutable: true,
        })
        .collect()
}

/// The hosts a bottle with `features` has its downloads kept for: those its features name, and the
/// apt repositories its image has.
pub fn cached_for(features: &[Feature]) -> Vec<Cached> {
    let mut cached: Vec<Cached> = features
        .iter()
        .filter_map(|f| f.cache.as_ref())
        .flat_map(|c| {
            c.hosts.iter().map(|h| Cached {
                host: h.to_lowercase(),
                exclude: c.exclude.clone(),
                include: vec![],
                ports: vec![HTTPS_PORT],
                immutable: false,
            })
        })
        .collect();
    let mut repositories = debian();
    repositories.extend(features.iter().flat_map(|f| f.apt.repositories.clone()));
    cached.extend(apt_cached(&repositories));
    cached
}

/// What a build keeps of what it downloads: what a bottle with every feature would, the hosts they
/// name and every apt repository, Debian's and theirs, so every build's policy is the same.
/// bottle-vm answers the https ones behind the machine's caching CA. apt trusts it for its repositories'
/// hosts (install_script), and an install.sh for the rest (TRUST_BUILD_CA).
///
/// And, in a build alone, what features name for one (buildCache). A host has one entry, the first:
/// what's named on one that's cached whole is kept as the rest of it is.
pub fn build_cached() -> Result<Vec<Cached>> {
    let all = std::iter::once(BASE.to_string())
        .chain(features::available())
        .map(|id| features::load(&id))
        .collect::<Result<Vec<_>>>()?;
    let mut cached = cached_for(&all);
    for named in all.iter().flat_map(|f| &f.build_cache) {
        match cached
            .iter_mut()
            .find(|c| c.host == named.host && c.ports.contains(&HTTPS_PORT))
        {
            Some(there) if there.include.is_empty() => {}
            Some(there) => there.include.extend(named.paths.clone()),
            None => cached.push(Cached {
                host: named.host.clone(),
                exclude: vec![],
                include: named.paths.clone(),
                ports: vec![HTTPS_PORT],
                immutable: true,
            }),
        }
    }
    Ok(cached)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repository(uri: &str) -> Repository {
        Repository {
            uri: uri.into(),
            suite: String::new(),
            components: vec![],
            key: String::new(),
        }
    }

    #[test]
    fn every_bottle_keeps_debians_packages_and_a_build_apts_alone() {
        let cached = cached_for(&[]);
        let debian = cached.iter().find(|c| c.host == "deb.debian.org").unwrap();
        let mut include = debian.include.clone();
        include.sort();
        assert_eq!(include, ["/debian-security/*.deb", "/debian/*.deb"]);
        assert_eq!(
            (&debian.ports[..], debian.immutable),
            (&[HTTP_PORT][..], true)
        );
        // Maven's hosts are the jvm feature's to cache in a bottle, and in every build, whose
        // install.sh steps trust the builds' CA.
        let hosts = |cached: Vec<Cached>| cached.into_iter().map(|c| c.host).collect::<Vec<_>>();
        let jvm = features::resolve(&["jvm".to_string()]).unwrap();
        assert!(hosts(cached_for(&jvm)).contains(&"repo.maven.apache.org".to_string()));
        let built = hosts(build_cached().unwrap());
        assert!(
            built.contains(&"repo.maven.apache.org".to_string())
                && built.contains(&"static.rust-lang.org".to_string())
                && built.contains(&"deb.debian.org".to_string())
        );
    }

    #[test]
    fn images_are_named_in_full_and_base_is_the_base_feature_on_debian() {
        assert_eq!(tag("base"), "localhost/bottle/base:latest");
        let recipe = base().unwrap();
        assert_eq!(recipe.on, On::Pull(DEBIAN.into()));
        assert!(matches!(&recipe.steps[4], Step::Env { env } if env["LANG"] == "C.UTF-8"));
        let (wired, env) = wire(&recipe.steps, BTreeMap::new());
        assert_eq!(env["LANG"], "C.UTF-8");
        let wired = serde_json::to_value(wired).unwrap();
        let steps = wired.as_array().unwrap();
        assert!(steps[0]["run"][2].as_str().unwrap().contains(
            "dist-upgrade -y --no-install-recommends ca-certificates git openssh-server sudo tini"
        ));
        assert_eq!(steps[1]["label"], PACKAGES_LABEL);
        assert_eq!(steps[2]["run"], json!(["/bin/sh", "-c", TRUST_BUILD_CA]));
        assert_eq!(
            steps[3]["run"],
            json!([
                "/bin/sh",
                "-c",
                INSTALLING,
                "base",
                "/bin/sh",
                "./install.sh"
            ])
        );
        // Its environment is the next steps', under their own.
        assert_eq!(steps[4]["env"]["LANG"], "C.UTF-8");
        assert_eq!(
            steps.last().unwrap()["run"],
            json!(["/bin/sh", "-c", DISTRUST_BUILD_CA])
        );
    }

    #[test]
    fn an_env_step_is_the_environment_of_the_steps_after_it_under_their_own() {
        let vars = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        let run = |env: BTreeMap<String, String>| Step::Run {
            run: vec!["true".into()],
            env,
            cwd: None,
        };
        let steps = [
            run(vars(&[("A", "own")])),
            Step::Env {
                env: vars(&[("A", "set"), ("B", "set")]),
            },
            run(vars(&[("B", "own")])),
            Step::Label {
                label: "l".into(),
                run: vec!["true".into()],
            },
        ];
        let (wired, env) = wire(&steps, vars(&[("A", "given"), ("C", "given")]));
        let envs: Vec<_> = (wired.iter())
            .map(|s| match s {
                image::Step::Run { env, .. } | image::Step::Label { env, .. } => env.clone(),
            })
            .collect();
        assert_eq!(
            envs,
            [
                vars(&[("A", "own"), ("C", "given")]),
                vars(&[("A", "set"), ("B", "own"), ("C", "given")]),
                vars(&[("A", "set"), ("B", "set"), ("C", "given")]),
            ]
        );
        assert_eq!(env, vars(&[("A", "set"), ("B", "set"), ("C", "given")]));
    }

    #[test]
    fn what_a_build_runs_is_a_shells_whatever_repositories_there_are() {
        let theirs = [repository("https://apt.example/stable")];
        let theirs: Vec<(String, &Repository)> =
            theirs.iter().map(|r| ("/key".into(), r)).collect();
        for script in [
            install_script(&[], &[], &["jq".into()]),
            install_script(&theirs, &["amd64".into()], &[]),
            update_script(&[]),
            TRUST_BUILD_CA.into(),
            DISTRUST_BUILD_CA.into(),
        ] {
            let checked = std::process::Command::new("sh")
                .args(["-n", "-c", &script])
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&checked.stderr);
            assert!(checked.status.success(), "{said} in {script}");
        }
    }

    #[test]
    fn a_script_is_run_by_its_hash_bang_line() {
        // It's run as the features directory has it, executable or not.
        let tmp = crate::tempdir::Dir::new();
        let script = tmp.path().join("install.sh");
        for (first, argv) in [
            ("#!/bin/bash -e", &["/bin/bash", "-e"][..]),
            ("#!/bin/sh", &["/bin/sh"]),
            ("set -e", &["/bin/sh"]),
        ] {
            std::fs::write(&script, format!("{first}\n")).unwrap();
            let mut expected: Vec<String> = argv.iter().map(|a| a.to_string()).collect();
            expected.push("./install.sh".into());
            assert_eq!(interpreter(&script).unwrap(), expected);
        }
    }

    #[test]
    fn a_trees_hash_tracks_names_contents_and_the_executable_bit() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = crate::tempdir::Dir::new();
        let install = tmp.path().join("install.sh");
        std::fs::write(&install, "apt-get install a\n").unwrap();
        let before = tree_hash(tmp.path()).unwrap();
        assert_eq!(tree_hash(tmp.path()).unwrap(), before);
        std::fs::write(&install, "apt-get install b\n").unwrap();
        let edited = tree_hash(tmp.path()).unwrap();
        std::fs::set_permissions(&install, std::fs::Permissions::from_mode(0o755)).unwrap();
        let executable = tree_hash(tmp.path()).unwrap();
        std::fs::write(tmp.path().join("extra"), "").unwrap();
        let more = tree_hash(tmp.path()).unwrap();
        let all: std::collections::BTreeSet<_> =
            [before, edited, executable, more].into_iter().collect();
        assert_eq!(all.len(), 4);
    }

    #[test]
    fn a_repositorys_packages_are_kept_and_only_those_on_its_schemes_port() {
        let kept = apt_cached(&[repository("https://downloads.example/claude/apt/stable/")]);
        assert_eq!(
            kept,
            [Cached {
                host: "downloads.example".into(),
                exclude: vec![],
                include: vec!["/claude/apt/stable/*.deb".into()],
                ports: vec![443],
                immutable: true,
            }]
        );
        assert_eq!(
            apt_cached(&[repository("http://deb.debian.org/debian")])[0].ports,
            [80]
        );
    }

    #[test]
    fn a_hosts_repositories_are_one_entry() {
        let [debian] = apt_cached(&debian()).try_into().unwrap();
        assert_eq!(debian.include, ["/debian/*.deb", "/debian-security/*.deb"]);
    }

    #[test]
    fn a_repositorys_sources_are_named_for_its_host_and_path() {
        let r = Repository {
            uri: "https://Packages.Example.com/apt/x_y/".into(),
            suite: "stable".into(),
            components: vec!["main".into()],
            key: "k.gpg".into(),
        };
        assert_eq!(list_name(&r), "packages.example.com-apt-x-y");
    }

    /// Runs UNCOMPRESS as apt does, on a package this makes. Only where there's dpkg-deb, which a
    /// Mac hasn't got.
    #[test]
    fn a_package_is_uncompressed_with_the_same_in_it_or_it_fails() {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;
        use std::process::{Command, Stdio};

        if Command::new("dpkg-deb").arg("--version").output().is_err() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("bottle-uncompress.{}", std::process::id()));
        let (tree, scratch) = (dir.join("tree"), dir.join("scratch"));
        fs::create_dir_all(tree.join("DEBIAN")).unwrap();
        fs::create_dir_all(&scratch).unwrap();
        fs::write(tree.join("file"), "a".repeat(100_001)).unwrap();
        let control = "Package: a\nVersion: 1\nArchitecture: all\nMaintainer: a\nDescription: a\n";
        fs::write(tree.join("DEBIAN/control"), control).unwrap();
        let script = scratch.join("uncompress");
        fs::write(&script, UNCOMPRESS).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

        let deb = |args: &[&str], path: &Path| {
            let ran = Command::new("dpkg-deb").args(args).arg(path).output();
            let ran = ran.unwrap();
            assert!(ran.status.success(), "{ran:?}");
            ran.stdout
        };
        let (good, bad) = (dir.join("a_1%3a1.deb"), dir.join("bad.deb"));
        let build = ["--root-owner-group", "--build", tree.to_str().unwrap()];
        deb(&build, &good);
        fs::write(&bad, "not a package").unwrap();
        let read = || [deb(&["--info"], &good), deb(&["--fsys-tarfile"], &good)];
        let (before, size) = (read(), fs::metadata(&good).unwrap().len());

        let run = |path: &Path| {
            let mut ran = Command::new(&script)
                .stdin(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let line = format!("{}\n", path.display());
            ran.stdin
                .take()
                .unwrap()
                .write_all(line.as_bytes())
                .unwrap();
            ran.wait_with_output().unwrap()
        };
        let ran = run(&good);
        assert!(ran.status.success(), "{ran:?}");
        // Nothing's left but the script and the package.
        assert_eq!(fs::read_dir(&scratch).unwrap().count(), 2);
        assert!(fs::metadata(&good).unwrap().len() > size.max(100_000));
        // All but the first line, which says the size.
        let after = read();
        let info = |said: &[u8]| {
            let said = String::from_utf8_lossy(said).into_owned();
            said.split_once("control archive")
                .map(|(_, rest)| rest.lines().skip(1).collect::<String>())
        };
        assert_eq!(info(&after[0]), info(&before[0]));
        assert_eq!(after[1], before[1]);

        let ran = run(&bad);
        assert!(!ran.status.success(), "{ran:?}");
        let said = String::from_utf8_lossy(&ran.stderr);
        assert!(said.contains("couldn't be uncompressed"), "{said}");
        assert_eq!(fs::read_to_string(&bad).unwrap(), "not a package");
        fs::remove_dir_all(&dir).unwrap();
    }
}
