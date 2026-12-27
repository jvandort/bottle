//! The commands on images: `images`, `image build`, `image rm`, and `create`, of a machine on one.

use std::io::{self, BufReader, Read, Write};
use std::{process, thread};

use bottle_formats::image::Build;
use bottle_image::{Context, Images};
use bottle_vm::machine::{self, New};
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;

use crate::FAILED;

/// `images --json`: those there are, oldest first.
pub fn list() -> io::Result<()> {
    println!("{}", serde_json::to_string(&bottle_image::list()?)?);
    Ok(())
}

/// `image build`: the build on stdin (bottle-formats's image.rs) done, and the image it made said.
pub fn build() -> io::Result<()> {
    let mut stdin = BufReader::new(io::stdin());
    let (build, tar) = Build::read(&mut stdin)?;
    // From here on, whoever asked going away, or a signal, ends it.
    let mut signals = Signals::new([SIGINT, SIGTERM, SIGHUP])?;
    thread::spawn(move || {
        for _ in signals.forever() {
            abandon("interrupted");
        }
    });
    thread::spawn(move || {
        while !matches!(stdin.read(&mut [0; 64]), Ok(0) | Err(_)) {}
        abandon("whoever asked is gone");
    });

    bottle_image::forget_left();
    let _using = bottle_image::using()?;
    let context = build.context.map(|c| Context {
        tar: tar.into(),
        target: c.target,
    });
    let images = Images {
        // If nobody's reading, stdin says so too.
        say: &|said: &[u8]| {
            let _ = io::stderr().write_all(said);
        },
    };
    let image = images.build(&build.recipe, &build.tag, context.as_ref(), &build.network)?;
    println!("{}", serde_json::to_string(&image)?);
    Ok(())
}

/// Ends this process, the machine it's building in deleted.
fn abandon(why: &str) {
    bottle_image::abandon();
    eprintln!("bottle-runner: {why}");
    process::exit(FAILED.into());
}

/// `image rm [IMAGE]...`: those images gone, but for what a machine or another image is on, and
/// then every disk no image is left on. Which images went is said, a line each.
pub fn remove(images: &[String]) -> io::Result<()> {
    for name in bottle_image::sweep(images)? {
        println!("{name}");
    }
    Ok(())
}

/// `create NAME --image IMAGE [OPTION]...`: bottle-vm's create, on the image's disks, with its
/// environment under what's given, and running what it runs.
pub fn create(name: &str, options: &[String]) -> io::Result<()> {
    let at = options.iter().position(|o| o == "--image");
    let at = at.expect("create has --image");
    let image = options.get(at + 1);
    let image = image.ok_or_else(|| io::Error::other("--image needs a value"))?;
    let mut new = New::given(&[&options[..at], &options[at + 2..]].concat())?;
    // Till the machine's on it, when it can't go.
    let _using = bottle_image::using()?;
    let image = bottle_image::named(image)?;
    let mut env = image.env.clone();
    env.extend(new.env);
    new.env = env.into_iter().collect();
    new.run = image.run();
    new.disks = image.disks;
    machine::make(name, new)
}
