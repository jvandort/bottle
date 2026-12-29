//! The commands that make disks by running a machine on them: `build`, and `oci pull`.

use std::collections::BTreeMap;
use std::io::{self, BufReader, Read, Write};
use std::{process, thread};

use bottle_build::{Builds, Context, On};
use bottle_formats::image::Build;
use bottle_oci::{Reference, Registry};
use bottle_vm::disks;
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;

use crate::FAILED;

/// `args`, which may be the options `allowed`.
fn options(args: &[String], allowed: &[&str]) -> io::Result<disks::Options> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    disks::Options::given(&words, allowed)
}

/// `build NAME (--parent DISK | --copy DISK) --size GIB [--label NAME=VALUE]...`: disk NAME, on
/// DISK, or a copy of it, made by the build on stdin (bottle-formats's image.rs), and said as `disk
/// ls --json` says one. Its labels are those given, and those its steps add. A copy's size is its
/// own.
pub fn build(name: &str, args: &[String]) -> io::Result<()> {
    let options = options(args, &["--size", "--parent", "--copy", "--label"])?;
    let (on, gib) = match (&options.parent, &options.copy) {
        (Some(disk), None) => (On::Parent(disk), options.size()?),
        (None, Some(disk)) => (On::Copy(disk), options.gib.unwrap_or(0)),
        (Some(_), Some(_)) => return Err(other("only one of --parent or --copy")),
        (None, None) => {
            return Err(other(
                "--parent DISK or --copy DISK is needed: what it's made on",
            ));
        }
    };
    let mut stdin = BufReader::new(io::stdin());
    let (build, tar) = Build::read(&mut stdin)?;
    // From here on, whoever asked going away, or a signal, ends it.
    abandoned_on_signals()?;
    thread::spawn(move || {
        while !matches!(stdin.read(&mut [0; 64]), Ok(0) | Err(_)) {}
        abandon("whoever asked is gone");
    });

    bottle_build::forget_left();
    let context = build.context.map(|c| Context {
        tar: tar.into(),
        target: c.target,
    });
    let builds = Builds { say: &say };
    builds.build(
        name,
        on,
        gib,
        options.labels,
        &build.steps,
        context.as_ref(),
        &build.network,
    )?;
    said(name)
}

/// `oci pull REF NAME --size GIB [--label NAME=VALUE]...`: disk NAME, on nothing, the image REF
/// names (a registry's: `debian:trixie-slim`, `name@sha256:...`), for the architecture of the
/// machines here, unpacked in it, and said as `disk ls --json` says one. Its labels are those
/// given, and its image's environment (OCI_ENV_LABEL). Only an image of one layer can be pulled.
pub fn pull(reference: &str, name: &str, args: &[String]) -> io::Result<()> {
    let mut options = options(args, &["--size", "--label"])?;
    let gib = options.size()?;
    abandoned_on_signals()?;
    bottle_build::forget_left();
    // What registries say is kept here.
    let kept = bottle_vm::home().join("registry");
    let mut registry = Registry::new(Reference::parse(reference)?, &kept);
    let image = registry
        .image(std::env::consts::ARCH)
        .map_err(|e| other(format!("{reference}: {e}")))?;
    let env: BTreeMap<&str, &str> = (image.config.env.iter().flatten())
        .filter_map(|kv| kv.split_once('='))
        .collect();
    options.labels.insert(
        bottle_formats::image::OCI_ENV_LABEL.into(),
        serde_json::to_string(&env)?,
    );
    let builds = Builds { say: &say };
    let layer = &image.layer;
    builds
        .import(name, gib, options.labels, || registry.layer(layer))
        .map_err(|e| other(format!("{reference}: layer {}: {e}", layer.digest)))?;
    said(name)
}

/// If nobody's reading, stdin says so too.
fn say(said: &[u8]) {
    let _ = io::stderr().write_all(said);
}

/// Disk `name`, as `disk ls --json` says one, on stdout.
fn said(name: &str) -> io::Result<()> {
    let listed = disks::list()?.into_iter().find(|d| d.name == name);
    let disk = listed.ok_or_else(|| other(format!("{name} was made, and isn't there")))?;
    println!("{}", serde_json::to_string(&disk)?);
    Ok(())
}

/// A signal ends this process, its builds abandoned.
fn abandoned_on_signals() -> io::Result<()> {
    let mut signals = Signals::new([SIGINT, SIGTERM, SIGHUP])?;
    thread::spawn(move || {
        for _ in signals.forever() {
            abandon("interrupted");
        }
    });
    Ok(())
}

/// Ends this process, the machine it's building in deleted.
fn abandon(why: &str) {
    bottle_build::abandon();
    eprintln!("bottle-runner: {why}");
    process::exit(FAILED.into());
}

fn other(message: impl Into<String>) -> io::Error {
    io::Error::other(message.into())
}
