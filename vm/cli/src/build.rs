//! `bottle-vm image`, `images` and `gc`: images, stages made in VMs, in a store (see bottle-disk's
//! build); each command that makes one prints the disks of the image it made, bottom first, as
//! `boot` takes them.
//!
//!     bottle-vm image build RECIPE [--tag TAG] [--network FILE | --net-direct]
//!     bottle-vm image import ARCHIVE [--network FILE | --net-direct]
//!     bottle-vm image pull REFERENCE [--network FILE | --net-direct]
//!     bottle-vm image tag IMAGE TAG
//!     bottle-vm image rm TAG
//!     bottle-vm images [--json]
//!     bottle-vm gc [IMAGE]...
//!
//! Its store is $BOTTLE_VM_HOME/stages. RECIPE is a JSON file, steps
//! run on the stage it's `from`, or on a copy of the one it's to `update` (see
//! bottle_disk::build::Recipe); ARCHIVE an OCI layout archive of
//! one image; REFERENCE an image in a registry (`debian:trixie-slim`, `name@sha256:...`), fetched
//! by curl, streamed into the import (see bottle_disk::registry). Images are a store's stages by
//! their tags (Store::tags): `image build` builds a recipe whose base is a registry's image (`pull`:
//! its reference) or one of the store's (`from`: a tag, or a stage's name; a relative mount source
//! is beside RECIPE), and tags what it made; `image tag` and `image rm` name and unname stages;
//! `images` lists the tags. gc keeps every tagged image, every machine's stages, running or not,
//! and IMAGEs'. Each VM is `bottle-vm boot`, this program again, its console kept for when it
//! fails; libkrun and the rest are found as boot finds them, and the network options are boot's: a
//! build's VM has the network they say. A build's cached https hosts are answered with the caching
//! CA builds share (BUILDS_CA), whose certificate a step asking for it (an environment variable
//! BOTTLE_BUILD_CA) is given: an apt step, which trusts it for those hosts.

use std::env;
use std::fs;
use std::io::{self, BufRead, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;

use bottle_agent_client::{Start, wait_for_agent};
use bottle_disk::Archive;
use bottle_disk::build::{Launch, Mount, Recipe, Run, Step, Store, Vm, left};
use bottle_disk::registry::{Reference, Registry};
use bottle_formats::listing::Image;
use bottle_net::policy::Decide as _;

use crate::boot::Net;
use crate::{FAILED, stall, store};

/// The caching CA builds' cached hosts are answered with.
const BUILDS_CA: &str = "bottle-builds";
/// What a step asks for the builds' CA's certificate by, in its environment.
const BUILD_CA: &str = "BOTTLE_BUILD_CA";

pub const USAGE: &str = "image build RECIPE [--tag TAG] [--network FILE | --net-direct] \
    | image import ARCHIVE [...] | image pull REFERENCE [...] | image tag IMAGE TAG | image rm TAG \
    | images [--json] | gc [IMAGE]...";

/// A build VM's size: builds compile things.
const CPUS: &str = "4";
const MEM_MIB: &str = "4096";

/// One argument, and the network options (see boot's Net), in any order; and the store.
fn one_and_net(args: Vec<String>, what: &str) -> Result<(String, PathBuf, Net), ExitCode> {
    let store = store();
    let mut positional = Vec::new();
    let mut net = Net::None;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match net.take(&arg, || args.next()) {
            Some(Ok(())) => {}
            Some(Err(e)) => return Err(crate::usage_error(&e)),
            None => positional.push(arg),
        }
    }
    match <[String; 1]>::try_from(positional) {
        Ok([a]) => Ok((a, store, net)),
        Err(_) => Err(crate::usage_error(what)),
    }
}

fn import(args: Vec<String>) -> ExitCode {
    let (archive, store, net) = match one_and_net(args, "image import needs ARCHIVE") {
        Ok(args) => args,
        Err(code) => return code,
    };
    report((|| {
        let store = store_at(&store)?;
        let archive = Archive::open(Path::new(&archive))?;
        let image = archive.image()?;
        let name = store.import(&image, |l| archive.layer(l), &Boot { net })?;
        store.disks(&name)
    })())
}

fn pull(args: Vec<String>) -> ExitCode {
    let (reference, store, net) = match one_and_net(args, "image pull needs REFERENCE") {
        Ok(args) => args,
        Err(code) => return code,
    };
    report((|| {
        let store = store_at(&store)?;
        let mut registry =
            Registry::new(Reference::parse(&reference)?, &store.dir.join("registry"));
        let image = registry.image()?;
        let name = store.import(&image, |l| registry.layer(l), &Boot { net })?;
        store.disks(&name)
    })())
}

/// `image build|import|pull|tag|rm`: images by their tags.
pub fn image(mut args: impl Iterator<Item = String>) -> ExitCode {
    let command = args.next();
    let mut args: Vec<String> = args.collect();
    if matches!(command.as_deref(), Some("tag" | "rm")) {
        args.push(store().to_string_lossy().into_owned());
    }
    match command.as_deref() {
        Some("build") => image_build(args),
        Some("import") => import(args),
        Some("pull") => pull(args),
        Some("tag") => match <[String; 3]>::try_from(args) {
            Ok([image, tag, store]) => report((|| {
                let store = store_for_reading(Path::new(&store))?;
                let name = store.resolve(&image)?;
                store.tag(&tag, &name)?;
                store.disks(&name)
            })()),
            Err(_) => crate::usage_error("image tag needs IMAGE and TAG"),
        },
        Some("rm") => match <[String; 2]>::try_from(args) {
            Ok([tag, store]) => report((|| {
                let store = store_for_reading(Path::new(&store))?;
                if !store.untag(&tag)? {
                    return Err(io::Error::other(format!("no image tagged {tag}")));
                }
                Ok(vec![])
            })()),
            Err(_) => crate::usage_error("image rm needs TAG"),
        },
        _ => crate::usage_error(USAGE),
    }
}

/// `image build RECIPE [--tag TAG]`: the recipe's base pulled (`pull`) or found (`from`, a tag or a
/// stage), the recipe built on it, and what it made tagged.
fn image_build(args: Vec<String>) -> ExitCode {
    let mut tag = None;
    let mut rest = Vec::new();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        if arg == "--tag" {
            match args.next() {
                Some(value) => tag = Some(value),
                None => return crate::usage_error("--tag needs a value"),
            }
        } else {
            rest.push(arg);
        }
    }
    let (recipe, store, net) = match one_and_net(rest, "image build needs RECIPE") {
        Ok(args) => args,
        Err(code) => return code,
    };
    report((|| {
        let store = store_at(&store)?;
        let json = fs::read(&recipe).map_err(|e| io::Error::other(format!("{recipe}: {e}")))?;
        let path = recipe;
        let mut recipe: Recipe =
            serde_json::from_slice(&json).map_err(|e| io::Error::other(format!("{path}: {e}")))?;
        if let Some(image) = &recipe.update {
            if recipe.pull.is_some() || recipe.from.is_some() {
                return Err(io::Error::other(format!(
                    "{path}: update alone, or pull or from"
                )));
            }
            recipe.update = Some(store.resolve(image)?);
        }
        let base = match (recipe.pull.take(), recipe.from.take()) {
            (Some(_), Some(_)) => {
                return Err(io::Error::other(format!("{path}: pull or from, not both")));
            }
            (Some(reference), None) => {
                let mut registry =
                    Registry::new(Reference::parse(&reference)?, &store.dir.join("registry"));
                let image = registry.image()?;
                Some(store.import(&image, |l| registry.layer(l), &Boot { net: net.clone() })?)
            }
            (None, Some(image)) => Some(store.resolve(&image)?),
            (None, None) => None,
        };
        give_builds_ca(&mut recipe, &net)?;
        recipe.from = base;
        // A mount's relative source is beside the recipe: a recipe sent with what it mounts.
        if let Some(mount) = &mut recipe.mount
            && mount.source.is_relative()
        {
            mount.source = Path::new(&path)
                .parent()
                .unwrap_or(Path::new("."))
                .join(&mount.source);
        }
        let name = store.build(&recipe, &Boot { net })?;
        if let Some(tag) = &tag {
            store.tag(tag, &name)?;
        }
        store.disks(&name)
    })())
}

/// The certificate of the builds' caching CA, for the hosts `net`'s policy terminates, in each of
/// the recipe's steps that asks for it (BUILD_CA in its environment).
fn give_builds_ca(recipe: &mut Recipe, net: &Net) -> io::Result<()> {
    let mut asking: Vec<&mut String> = recipe
        .steps
        .iter_mut()
        .filter_map(|step| match step {
            Step::Run { env, .. } | Step::Env { env } => env.get_mut(BUILD_CA),
            Step::Label { .. } => None,
        })
        .collect();
    if asking.is_empty() {
        return Ok(());
    }
    let hosts = match net {
        Net::Policy(path) => crate::boot::policy(path)?.terminated_hosts(),
        _ => vec![],
    };
    let certificate = bottle_net::ca::certificate(BUILDS_CA, &hosts)?.unwrap_or_default();
    for env in &mut asking {
        **env = certificate.clone();
    }
    Ok(())
}

/// `images [--json]`: the store's tags, each with its stage, disks and labels.
pub fn images(args: impl Iterator<Item = String>) -> ExitCode {
    let args: Vec<String> = args.collect();
    let store = store();
    let json = match args.as_slice() {
        [] => false,
        [flag] if flag == "--json" => true,
        _ => return crate::usage_error(USAGE),
    };
    let listed = (|| -> io::Result<Vec<Image>> {
        let store = store_for_reading(&store)?;
        let mut images = Vec::new();
        for (tag, name) in store.tags()? {
            // A tag whose stage is gone (deleted by hand) is listed as such, not an error.
            let (disks, labels) = match store.stage(&name) {
                Ok(stage) => (store.disks(&name)?, stage.labels),
                Err(_) => (vec![], Default::default()),
            };
            images.push(Image {
                tag,
                name,
                disks,
                labels,
            });
        }
        Ok(images)
    })();
    match listed {
        Ok(images) if json => {
            println!("{}", serde_json::to_string(&images).unwrap());
            ExitCode::SUCCESS
        }
        Ok(images) => {
            for image in images {
                println!("{}\t{}", image.tag, image.name);
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("bottle-vm: {e}");
            ExitCode::from(FAILED)
        }
    }
}

/// `gc STORE [IMAGE]...`: deletes the stages in STORE no machine uses, and none of IMAGEs (top
/// stages' names, or disks) or of its tagged images is made of. What a machine uses is safe
/// whether it runs or not.
pub fn gc(args: impl Iterator<Item = String>) -> ExitCode {
    let keep: Vec<String> = args.collect();
    let store = store();
    let result = (|| -> io::Result<Vec<String>> {
        let store = store_for_reading(&store)?;
        let mut kept = std::collections::BTreeSet::new();
        let in_use = crate::machine::disks_in_use()?;
        for name in store.tags()?.values() {
            // A tag whose stage is gone keeps nothing.
            if let Ok(disks) = store.disks(name) {
                kept.extend(disks);
            }
        }
        let named = keep.iter().map(|k| {
            let name = Path::new(k)
                .file_stem()
                .map_or(k.clone(), |s| s.to_string_lossy().into_owned());
            store.disks(&name)
        });
        // One that isn't there has nothing to keep.
        for disks in named.flatten() {
            kept.extend(disks);
        }
        kept.extend(in_use);
        let kept: std::collections::BTreeSet<PathBuf> = kept
            .into_iter()
            .map(|d| fs::canonicalize(&d).unwrap_or(d))
            .collect();
        let mut deleted = Vec::new();
        for name in store.names()? {
            let disk = fs::canonicalize(store.disk(&name)).unwrap_or(store.disk(&name));
            if !kept.contains(&disk) {
                store.remove(&name)?;
                deleted.push(name);
            }
        }
        Ok(deleted)
    })();
    match result {
        Ok(deleted) => {
            for name in deleted {
                println!("deleted {name}");
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("bottle-vm: {e}");
            ExitCode::from(FAILED)
        }
    }
}

fn store_at(dir: &Path) -> io::Result<Store> {
    fs::create_dir_all(dir)?;
    Ok(Store {
        dir: dir.to_path_buf(),
        mke2fs: crate::mke2fs()?,
    })
}

/// The store at `dir`, for what makes no disk (tags, listing, gc): mke2fs needn't be there.
fn store_for_reading(dir: &Path) -> io::Result<Store> {
    fs::create_dir_all(dir)?;
    Ok(Store {
        dir: dir.to_path_buf(),
        mke2fs: crate::mke2fs().unwrap_or_default(),
    })
}

fn report(disks: io::Result<Vec<PathBuf>>) -> ExitCode {
    match disks {
        Ok(disks) => {
            for disk in disks {
                println!("{}", disk.display());
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("bottle-vm: {e}");
            ExitCode::from(FAILED)
        }
    }
}

/// Deletes the sockets and consoles builds that were killed left in `dir` (see
/// bottle_disk::build::left).
fn forget_left(dir: &Path) {
    let pid = |name: &str| {
        let rest = name.strip_prefix("bottle-build-")?;
        let (rest, kind) = rest.split_once('.')?;
        (["sock", "sock.net", "console"].contains(&kind))
            .then(|| rest.split_once('-')?.0.parse().ok())
            .flatten()
    };
    for path in left(dir, pid) {
        let _ = fs::remove_file(path);
    }
}

/// Boots build VMs with `bottle-vm boot`.
struct Boot {
    net: Net,
}

struct Booted {
    child: Child,
    socket: PathBuf,
    console: PathBuf,
    /// What its boot says, passed on but for each cached request's line, counted instead.
    said: Option<thread::JoinHandle<Downloads>>,
}

/// A build's requests to the hosts it caches, by what became of them (see bottle-net's cache).
#[derive(Default)]
struct Downloads {
    kept: usize,
    hit: usize,
    other: usize,
}

/// Passes on what a build's VM's boot says, to this process's stderr, but for the line each request to a
/// cached host makes: a build's output is its steps', and those are counted, for one line at its end.
fn relay(stderr: impl Read) -> Downloads {
    let mut downloads = Downloads::default();
    for line in io::BufReader::new(stderr).lines().map_while(Result::ok) {
        // "bottle-vm: GET https://host/path stored 200"
        let words: Vec<&str> = line.split(' ').collect();
        match words.as_slice() {
            ["bottle-vm:", method, _, outcome, _]
                if method.chars().all(|c| c.is_ascii_uppercase()) =>
            {
                match *outcome {
                    "stored" => downloads.kept += 1,
                    "hit" => downloads.hit += 1,
                    _ => downloads.other += 1,
                }
            }
            _ => eprintln!("{line}"),
        }
    }
    downloads
}

impl Launch for Boot {
    fn launch(
        &self,
        lowers: &[PathBuf],
        upper: &Path,
        mount: Option<&Mount>,
    ) -> io::Result<Box<dyn Vm>> {
        // A unix socket's path has room for only so many characters (104 on macOS): in the
        // temporary directory, not the store.
        static N: AtomicU32 = AtomicU32::new(0);
        forget_left(&env::temp_dir());
        let base = env::temp_dir().join(format!(
            "bottle-build-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let socket = base.with_extension("sock");
        let console = base.with_extension("console");
        let child = Command::new(env::current_exe()?)
            .arg("boot")
            .arg(&socket)
            .arg(upper)
            .args(lowers)
            .args(self.net.args())
            .args(match self.net {
                // An image's apt repositories' https answered with the builds' caching CA.
                Net::Policy(_) => vec!["--ca", BUILDS_CA],
                _ => vec![],
            })
            .args(mount.into_iter().flat_map(|m| {
                [
                    "--mount".to_string(),
                    format!("{}:{}", m.source.display(), m.target),
                ]
            }))
            .args(["--cpus", CPUS, "--mem", MEM_MIB, "--console"])
            .arg(&console)
            .stdin(Stdio::null())
            // Not this process's, which is read to its end: a VM outliving it would hold that up.
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut child = child;
        let said = child
            .stderr
            .take()
            .map(|stderr| thread::spawn(move || relay(stderr)));
        let mut booted = Booted {
            child,
            socket,
            console,
            said,
        };
        let socket = booted.socket.clone();
        // Dropped if it doesn't answer: killed.
        wait_for_agent(&socket, crate::BOOT_TIMEOUT, || {
            matches!(booted.child.try_wait(), Ok(None))
        })
        .map_err(|e| booted.with_console(e))?;
        Ok(Box::new(booted))
    }
}

impl Booted {
    /// Watches a step: one that goes quiet has what the VM's doing said, so a build that's stuck
    /// says where (see stall).
    fn watch(&self) -> stall::Watch {
        let (socket, console, pid) = (self.socket.clone(), self.console.clone(), self.child.id());
        stall::Watch::start(stall::QUIET, move |quiet| {
            let mut said = vec![format!(
                "bottle-vm: nothing from this step in {} seconds; the VM (process {pid} here) is running:",
                quiet.as_secs()
            )];
            said.extend(stall::look(&socket));
            let console = fs::read_to_string(&console).unwrap_or_default();
            let tail: Vec<&str> = console.lines().rev().take(20).collect();
            if !tail.is_empty() {
                said.push("its console, at the end:".into());
                said.extend(tail.into_iter().rev().map(String::from));
            }
            eprintln!("{}", said.join("\n  "));
        })
    }

    /// `e`, and the end of the VM's console, which says why, if anything does.
    fn with_console(&self, e: io::Error) -> io::Error {
        let console = fs::read_to_string(&self.console).unwrap_or_default();
        let tail: Vec<&str> = console.lines().rev().take(20).collect();
        let tail: Vec<&str> = tail.into_iter().rev().collect();
        io::Error::other(format!(
            "{e}\nthe VM's console, at the end:\n{}",
            tail.join("\n")
        ))
    }
}

impl Vm for Booted {
    fn run(&self, run: Run, stdin: Box<dyn Read + Send>) -> io::Result<()> {
        let start = Start {
            argv: run.argv,
            env: run.env,
            cwd: Some(run.cwd),
            ..Start::default()
        };
        let watch = self.watch();
        bottle_agent_client::run_to(&self.socket, start, stdin, || watch.stderr())
    }

    fn output(&self, run: Run) -> io::Result<Vec<u8>> {
        let start = Start {
            argv: run.argv,
            env: run.env,
            cwd: Some(run.cwd),
            ..Start::default()
        };
        let watch = self.watch();
        bottle_agent_client::output(&self.socket, start, &mut watch.stderr())
    }

    fn stop(&self) -> io::Result<()> {
        bottle_agent_client::stop(&self.socket).map_err(|e| io::Error::other(e.to_string()))
    }

    fn wait(mut self: Box<Self>) -> io::Result<()> {
        let status = self.child.wait()?;
        if let Some(Ok(d)) = self.said.take().map(|t| t.join())
            && d.kept + d.hit + d.other > 0
        {
            eprintln!(
                "bottle-vm: cached hosts: {} answered from the cache, {} kept, {} passed on",
                d.hit, d.kept, d.other
            );
        }
        if status.success() {
            Ok(())
        } else {
            Err(self.with_console(io::Error::other(format!("the VM ended so: {status}"))))
        }
    }
}

impl Drop for Booted {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_file(&self.socket);
        let _ = fs::remove_file(&self.console);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_builds_vm_says_what_it_would_but_each_cached_request_is_counted() {
        let said = "bottle-vm: GET http://deb.example/a.deb stored 200\n\
                    bottle-vm: GET https://deb.example/b.deb hit 200\n\
                    bottle-vm: GET http://deb.example/InRelease passed 200\n\
                    bottle-vm: refused 10.0.0.1:80: not allowed\n";
        let d = relay(said.as_bytes());
        assert_eq!((d.kept, d.hit, d.other), (1, 1, 1));
    }
}
