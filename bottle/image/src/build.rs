//! An image built: a machine of bottle-vm's made for it, the recipe's steps run there, and its disk
//! kept. The machine is gone after, however it ended.

use std::collections::BTreeMap;
use std::io::{self, Cursor, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::thread;

use bottle_formats::image::{Image, Network, On, Recipe, Step};
use bottle_vm::machine::{self, New};
use bottle_vm::{Start, disks};
use sha2::{Digest, Sha256};

use crate::oci::{self, Layer};
use crate::registry::{Reference, Registry};
use crate::{BUILD, IMAGE, Kept, PULLED, hex, list, other, stall};

/// What the names of images are made of, after their inputs: one made differently gets a new name.
const FORMAT: &str = "bottle-image 1";

/// A build's machine's size: builds compile things.
const CPUS: u64 = 4;
const MEM_MIB: u32 = 4096;

/// Where what's said as an image is made goes: a build's progress, and each step's output.
pub trait Say: Sync {
    fn say(&self, said: &[u8]);
}

impl<F: Fn(&[u8]) + Sync> Say for F {
    fn say(&self, said: &[u8]) {
        self(said);
    }
}

/// A tar whose content a build's steps have at `target` in the machine. A target under /run is in
/// memory, and leaves nothing on the image's disk.
pub struct Context {
    pub tar: Arc<[u8]>,
    pub target: String,
}

/// What a build's machine is made on.
#[derive(Default)]
struct Under {
    disks: Vec<String>,
    copy: Option<String>,
}

/// What builds images.
pub struct Images<'a> {
    pub say: &'a dyn Say,
}

/// The builds' machines there are now, by name. None once they're abandoned.
static BUILDING: Mutex<Option<Vec<String>>> = Mutex::new(Some(Vec::new()));

/// Ends every build of this process: their machines are deleted, and none is made after. For when
/// it's about to exit without finishing.
pub fn abandon() {
    // Held until they're gone: a build that fails for its machine's going waits to say so, which
    // could end the process first.
    let mut building = BUILDING.lock().unwrap_or_else(|e| e.into_inner());
    for name in building.take().into_iter().flatten() {
        let _ = machine::delete_now(&name, true);
    }
}

impl Images<'_> {
    /// Builds `recipe` as an image of `tag`, or finds it built.
    pub fn build(
        &self,
        recipe: &Recipe,
        tag: &str,
        context: Option<&Context>,
        network: &Network,
    ) -> io::Result<Image> {
        let base = match &recipe.on {
            On::Pull(reference) => Some(self.pull(reference)?),
            On::Image(image) | On::Update(image) => Some(named(image)?),
            On::Nothing => None,
        };
        let updating = matches!(recipe.on, On::Update(_));
        let mut start = Under::default();
        let mut kept = Kept {
            tag: tag.into(),
            ..Kept::default()
        };
        if let Some(base) = base {
            start.disks = base.disks;
            if updating {
                start.copy = start.disks.pop();
            }
            (kept.env, kept.labels) = (base.env, base.labels);
            kept.labels.remove(PULLED);
            (kept.entrypoint, kept.cmd) = (base.entrypoint, base.cmd);
        }
        kept.lowers = start.disks.clone();
        kept.labels.extend(recipe.labels.clone());
        for (ours, given) in [
            (&mut kept.entrypoint, &recipe.entrypoint),
            (&mut kept.cmd, &recipe.cmd),
        ] {
            if let Some(given) = given {
                ours.clone_from(given);
            }
        }
        let name = name_of(&serde_json::json!({
            "tag": tag,
            "disks": start.disks,
            "copy": start.copy,
            "context": context.map(|c| (hex(&Sha256::digest(&c.tar)), &c.target)),
            "steps": recipe.steps,
            "entrypoint": kept.entrypoint,
            "cmd": kept.cmd,
            "labels": kept.labels,
        }));
        self.make(&name, &start, network, kept, |machine, kept| {
            if let Some(c) = context {
                machine.unpack(&c.target, Cursor::new(Arc::clone(&c.tar)))?;
            }
            for step in &recipe.steps {
                match step {
                    Step::Run { run, env, cwd } => {
                        let env = kept.env.iter().chain(env);
                        machine.run(run, env, cwd.as_deref(), None)?;
                    }
                    Step::Env { env } => kept.env.extend(env.clone()),
                    Step::Label { label, run } => {
                        let mut said = Vec::new();
                        let env = kept.env.iter();
                        machine.run(run, env, None, Some(&mut said))?;
                        let said = String::from_utf8_lossy(&said).trim().to_string();
                        kept.labels.insert(label.clone(), said);
                    }
                }
            }
            Ok(())
        })
    }

    /// A registry's image, for the architecture of the machines here, or the one there is of it.
    fn pull(&self, reference: &str) -> io::Result<Image> {
        // What registries say is kept here.
        let kept = bottle_vm::home().join("registry");
        let mut registry = Registry::new(Reference::parse(reference)?, &kept);
        let image = registry
            .image(std::env::consts::ARCH)
            .map_err(|e| other(format!("{reference}: {e}")))?;
        self.import(reference, &image, |l| registry.layer(l))
    }

    /// Imports `image`, called `reference`, its layer's tar as `layer` reads it: one disk, unpacked on
    /// nothing. It's named by its layer, which isn't read for one there already.
    pub fn import<'a>(
        &self,
        reference: &str,
        image: &oci::Image,
        layer: impl Fn(&Layer) -> io::Result<Box<dyn Read + Send + 'a>> + Sync,
    ) -> io::Result<Image> {
        let config = image.config.clone();
        let mut labels = config.labels.unwrap_or_default();
        labels.insert(PULLED.into(), reference.into());
        let kept = Kept {
            env: config
                .env
                .iter()
                .flatten()
                .filter_map(|kv| kv.split_once('='))
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            entrypoint: config.entrypoint.unwrap_or_default(),
            cmd: config.cmd.unwrap_or_default(),
            labels,
            ..Kept::default()
        };
        let name = name_of(&serde_json::json!({"layers": [image.layer.diff_id]}));
        self.make(
            &name,
            &Under::default(),
            &Network::None,
            kept,
            |machine, _| {
                let (reader, mut writer) = io::pipe()?;
                let (open, l) = (&layer, &image.layer);
                let (read, unpacked) = thread::scope(|scope| {
                    let reading =
                        scope.spawn(move || io::copy(&mut open(l)?, &mut writer).map(drop));
                    let unpacked = machine.unpack("/", reader);
                    (reading.join().unwrap(), unpacked)
                });
                // What went wrong reading it comes first: that unpacking it failed only followed.
                (read.and(unpacked))
                    .map_err(|e| other(format!("layer {}: {e}", image.layer.digest)))
            },
        )
    }

    /// Makes image `name`, unless it's there: `steps` run in a machine on `start`, and its disk kept
    /// as `kept` says, which they may add to.
    fn make(
        &self,
        name: &str,
        start: &Under,
        network: &Network,
        mut kept: Kept,
        steps: impl FnOnce(&Machine, &mut Kept) -> io::Result<()>,
    ) -> io::Result<Image> {
        let there = |images: Vec<Image>| images.into_iter().find(|i| i.name == name);
        if let Some(image) = there(list()?) {
            return Ok(image);
        }
        let machine = Machine::new(self, start, network)?;
        steps(&machine, &mut kept)?;
        machine.say_cached();
        let label = serde_json::to_string(&kept)?;
        let labels = BTreeMap::from([(IMAGE.to_string(), label)]);
        let done = disks::keep(&machine.name, name, labels);
        // Another build of the same may have finished first: its disk is as good.
        match (there(list()?), done) {
            (Some(image), _) => Ok(image),
            (None, Err(e)) => Err(e),
            (None, Ok(_)) => Err(other(format!("{name} was kept, and isn't there"))),
        }
    }
}

/// The image there is called `image`.
pub fn named(image: &str) -> io::Result<Image> {
    (list()?.into_iter())
        .find(|i| i.name == image)
        .ok_or_else(|| other(format!("no image {image}")))
}

/// Deletes the machines of builds that were killed, and so couldn't.
pub fn forget_left() {
    for machine in machine::all() {
        let builder = machine.made.as_ref().and_then(|m| m.labels.get(BUILD));
        let pid = builder
            .and_then(|pid| pid.parse().ok())
            .and_then(rustix::process::Pid::from_raw);
        if pid.is_some_and(|pid| {
            rustix::process::test_kill_process(pid) == Err(rustix::io::Errno::SRCH)
        }) {
            let _ = machine::delete_now(&machine.name, true);
        }
    }
}

fn name_of(inputs: &serde_json::Value) -> String {
    hex(&Sha256::digest(format!("{FORMAT}\n{inputs}\n")))[..32].to_string()
}

/// A build's machine, running: deleted when dropped, unless its disk was kept, which ends it.
struct Machine<'a> {
    images: &'a Images<'a>,
    name: String,
}

/// Says what's written to it, and that the step was heard from.
struct Saying<'a>(&'a dyn Say, &'a stall::Watch);

impl Write for Saying<'_> {
    fn write(&mut self, said: &[u8]) -> io::Result<usize> {
        self.1.heard();
        self.0.say(said);
        Ok(said.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> Machine<'a> {
    fn new(images: &'a Images, start: &Under, network: &Network) -> io::Result<Machine<'a>> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let pid = std::process::id();
        let name = format!("build-{pid}-{}", NEXT.fetch_add(1, Ordering::Relaxed));
        let new = New {
            disks: start.disks.clone(),
            from: start.copy.clone(),
            cpus: CPUS,
            mem_mib: MEM_MIB,
            // None, which would be put in the image's /etc/hosts.
            hostname: Some(String::new()),
            labels: BTreeMap::from([(BUILD.to_string(), pid.to_string())]),
            network: match network {
                Network::Policy(policy) => Some(policy.clone()),
                Network::Direct | Network::None => None,
            },
            ..New::default()
        };
        // Made while no one can abandon it, so there's none that nobody knows of.
        let mut building = BUILDING.lock().unwrap_or_else(|e| e.into_inner());
        let known = building.as_mut().ok_or_else(|| other("interrupted"))?;
        machine::make(&name, new)?;
        known.push(name.clone());
        drop(building);
        let machine = Machine { images, name };
        machine::start_now(&machine.name, matches!(network, Network::Direct))?;
        Ok(machine)
    }

    /// Runs `argv` in it, as root (a build's machine has no other user), and what it says said, but
    /// for its stdout if that's to go `into` something. An error unless it exits 0.
    fn run<'e>(
        &self,
        argv: &[String],
        env: impl Iterator<Item = (&'e String, &'e String)>,
        cwd: Option<&str>,
        into: Option<&mut Vec<u8>>,
    ) -> io::Result<()> {
        // Each once: the last one given is the step's.
        let env: BTreeMap<_, _> = env.collect();
        let start = Start {
            argv: argv.to_vec(),
            env: env
                .into_iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            cwd: Some(cwd.unwrap_or("/").into()),
            ..Start::default()
        };
        self.watched(|say| {
            let (_, controls) = channel();
            let (name, mut errors) = (&self.name, Saying(say.0, say.1));
            let status = match into {
                Some(into) => machine::run(name, start, io::empty(), into, &mut errors, controls),
                None => machine::run(name, start, io::empty(), say, &mut errors, controls),
            };
            match status.map_err(|e| self.lost(&format!("{}: {e}", shown(argv))))? {
                0 => Ok(()),
                status => Err(other(format!("{} failed (exit {status})", shown(argv)))),
            }
        })
    }

    /// The tar `tar`, unpacked in `dir` there.
    fn unpack(&self, dir: &str, tar: impl Read + Send + 'static) -> io::Result<()> {
        self.watched(|say| {
            machine::unpack_from(&self.name, dir, tar, say).map_err(|e| self.lost(&e.to_string()))
        })
    }

    /// `why` something couldn't be run in it, with what its logs say, as they may say more.
    fn lost(&self, why: &str) -> io::Error {
        other(format!(
            "{why}\nthe machine's logs, at the end:\n{}",
            self.tail(20)
        ))
    }

    /// Does `step`, which says what it says to what it's given. If it goes quiet, what the machine is
    /// doing is said (see stall).
    fn watched(&self, step: impl FnOnce(&mut Saying) -> io::Result<()>) -> io::Result<()> {
        let watch = stall::Watch::default();
        let ended = AtomicBool::new(false);
        thread::scope(|scope| {
            let watching = scope.spawn(|| {
                watch.until(&ended, stall::QUIET, |quiet| self.say_stalled(quiet));
            });
            let done = step(&mut Saying(self.images.say, &watch));
            ended.store(true, Ordering::Relaxed);
            watching.thread().unpark();
            done
        })
    }

    fn logs(&self) -> String {
        String::from_utf8_lossy(&machine::logs_of(&self.name).unwrap_or_default()).into_owned()
    }

    fn tail(&self, lines: usize) -> String {
        let logs = self.logs();
        let all: Vec<&str> = logs.lines().collect();
        all[all.len().saturating_sub(lines)..].join("\n")
    }

    fn say_stalled(&self, quiet: std::time::Duration) {
        let mut said = vec![format!(
            "nothing from this step in {} seconds. {} is running:",
            quiet.as_secs(),
            self.name
        )];
        let name = self.name.clone();
        let looked = stall::look(stall::ANSWER, move || {
            let start = Start {
                argv: ["sh", "-c", stall::LOOK].map(String::from).into(),
                cwd: Some("/".into()),
                ..Start::default()
            };
            let ((_, controls), mut said) = (channel(), Vec::new());
            let status = machine::run(
                &name,
                start,
                io::empty(),
                &mut said,
                &mut io::sink(),
                controls,
            )?;
            Ok((status, said))
        });
        said.extend(looked.unwrap_or_else(|e| vec![format!("it can't say: {e}")]));
        said.push("its logs, at the end:".into());
        said.extend(self.tail(20).lines().map(String::from));
        let said = said.join("\n  ") + "\n";
        self.images.say.say(said.as_bytes());
    }

    /// Says what became of its requests to the hosts its policy caches, if it made any, from the line
    /// its VM's log has for each.
    fn say_cached(&self) {
        let (hit, kept, passed) = cached(&self.logs());
        if hit + kept + passed > 0 {
            let said = format!(
                "cached hosts: {hit} answered from the cache, {kept} kept, {passed} passed on\n"
            );
            self.images.say.say(said.as_bytes());
        }
    }
}

impl Drop for Machine<'_> {
    fn drop(&mut self) {
        let mut building = BUILDING.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(building) = building.as_mut() {
            building.retain(|name| *name != self.name);
            // Gone already, if its disk was kept.
            let _ = machine::delete_now(&self.name, true);
        }
    }
}

/// `argv` as an error says it: a script is too long to say whole.
fn shown(argv: &[String]) -> String {
    let line = argv.join(" ").replace('\n', " ");
    match line.char_indices().nth(100) {
        Some((at, _)) => format!("{}...", &line[..at]),
        None => line,
    }
}

/// How many requests `log` says were answered from the cache, kept in it, and passed on:
/// "bottle-vm: GET https://host/path stored 200", say.
fn cached(log: &str) -> (usize, usize, usize) {
    let (mut hit, mut kept, mut passed) = (0, 0, 0);
    for line in log.lines() {
        let words: Vec<&str> = line.split(' ').collect();
        if let ["bottle-vm:", method, _, outcome, _] = words.as_slice()
            && method.chars().all(|c| c.is_ascii_uppercase())
        {
            match *outcome {
                "stored" => kept += 1,
                "hit" => hit += 1,
                _ => passed += 1,
            }
        }
    }
    (hit, kept, passed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_to_cached_hosts_are_counted_by_what_became_of_them() {
        let log = "boot.log:\n\
                   bottle-vm: GET http://deb.example/a.deb stored 200\n\
                   bottle-vm: GET https://deb.example/b.deb hit 200\n\
                   bottle-vm: GET http://deb.example/InRelease passed 200\n\
                   bottle-vm: refused 10.0.0.1:80: not allowed\n";
        assert_eq!(cached(log), (1, 1, 1));
    }
}
