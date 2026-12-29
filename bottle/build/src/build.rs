//! A disk built: made on a disk, or a copy of one, a machine of bottle-vm's made with it at /, the
//! steps run there, and the disk kept, labelled, by the name asked for. The machine is gone after,
//! however it ended, and the disk too unless it's kept.

use std::collections::BTreeMap;
use std::io::{self, Cursor, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::thread;

use bottle_formats::image::{Network, Step};
use bottle_vm::New;
use bottle_vm::{Start, disks};

use crate::{BUILD, other, stall};

/// A build's machine's size: builds compile things.
const CPUS: u64 = 4;
const MEM_MIB: u32 = 4096;

/// Where what's said as a disk is made goes: a build's progress, and each step's output.
pub trait Say: Sync {
    fn say(&self, said: &[u8]);
}

impl<F: Fn(&[u8]) + Sync> Say for F {
    fn say(&self, said: &[u8]) {
        self(said);
    }
}

/// A tar whose content a build's steps have at `target` in the machine. A target under /run is in
/// memory, and leaves nothing on the disk.
pub struct Context {
    pub tar: Arc<[u8]>,
    pub target: String,
}

/// What a build's disk is made on.
#[derive(Clone, Copy)]
pub enum On<'a> {
    /// A new disk, of the size asked for, on this one.
    Parent(&'a str),
    /// A copy of this one, on its parent: its size is its own.
    Copy(&'a str),
    /// A new disk on nothing.
    Nothing,
}

impl On<'_> {
    /// Makes disk `name` on it, `gib` big, but for a copy.
    fn make(&self, name: &str, gib: u64) -> io::Result<()> {
        let store = bottle_vm::disk_store();
        let held = store.lock()?;
        let parent = match self {
            On::Copy(copy) => {
                let copy = store.reading(copy)?;
                return held.copy(&copy, name, &disks::in_use()?);
            }
            On::Parent(parent) => Some(*parent),
            On::Nothing => None,
        };
        held.create(name, gib, parent, BTreeMap::new(), &disks::in_use()?)
    }
}

/// Deletes disk `name`.
fn remove(name: &str) -> io::Result<()> {
    let held = bottle_vm::disk_store().lock()?;
    held.remove(name, &disks::in_use()?)
}

/// What builds disks.
pub struct Builds<'a> {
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
        let _ = bottle_vm::delete_now(&name, true);
        let _ = remove(&name);
    }
}

impl Builds<'_> {
    /// Makes disk `name` on `on`, `gib` big, with `steps` run on it, given `context`, and `labels`,
    /// with what its Label steps add.
    #[allow(clippy::too_many_arguments)]
    pub fn build(
        &self,
        name: &str,
        on: On,
        gib: u64,
        labels: BTreeMap<String, String>,
        steps: &[Step],
        context: Option<&Context>,
        network: &Network,
    ) -> io::Result<()> {
        self.make(name, on, gib, network, labels, |machine, labels| {
            if let Some(c) = context {
                machine.unpack(&c.target, Cursor::new(Arc::clone(&c.tar)))?;
            }
            for step in steps {
                match step {
                    Step::Run { run, env, cwd } => {
                        machine.run(run, env, cwd.as_deref(), None)?;
                    }
                    Step::Label { label, run, env } => {
                        let mut said = Vec::new();
                        machine.run(run, env, None, Some(&mut said))?;
                        let said = String::from_utf8_lossy(&said).trim().to_string();
                        labels.insert(label.clone(), said);
                    }
                }
            }
            Ok(())
        })
    }

    /// Makes disk `name` on nothing, `gib` big, with `labels`, the tar `layer` opens unpacked at /.
    /// What went wrong reading it is said before that unpacking it failed, which only followed.
    pub fn import<'r>(
        &self,
        name: &str,
        gib: u64,
        labels: BTreeMap<String, String>,
        layer: impl FnOnce() -> io::Result<Box<dyn Read + Send + 'r>> + Send,
    ) -> io::Result<()> {
        self.make(
            name,
            On::Nothing,
            gib,
            &Network::None,
            labels,
            |machine, _| {
                let (reader, mut writer) = io::pipe()?;
                let (read, unpacked) = thread::scope(|scope| {
                    let reading =
                        scope.spawn(move || io::copy(&mut layer()?, &mut writer).map(drop));
                    let unpacked = machine.unpack("/", reader);
                    (reading.join().unwrap(), unpacked)
                });
                read.and(unpacked)
            },
        )
    }

    /// Makes disk `name`: `steps` run in a machine on `on`, and its disk kept with `labels`, which
    /// they may add to.
    fn make(
        &self,
        name: &str,
        on: On,
        gib: u64,
        network: &Network,
        mut labels: BTreeMap<String, String>,
        steps: impl FnOnce(&Machine, &mut BTreeMap<String, String>) -> io::Result<()>,
    ) -> io::Result<()> {
        if !bottle_disk::store::is_name(name) {
            return Err(other(format!("{name:?}: not a disk's name")));
        }
        if bottle_vm::disk_store().exists(name) {
            return Err(other(format!("there's a disk {name} already")));
        }
        let mut machine = Machine::new(self, on, gib, network)?;
        steps(&machine, &mut labels)?;
        machine.say_cached();
        machine.keep(name, labels)
    }
}

/// Whether `name` is a build's, its machine's or disk's, whose process is gone.
fn left(name: &str) -> bool {
    let pid = (name.strip_prefix("build-"))
        .and_then(|rest| rest.split('-').next())
        .and_then(|pid| pid.parse().ok())
        .and_then(rustix::process::Pid::from_raw);
    pid.is_some_and(|pid| rustix::process::test_kill_process(pid) == Err(rustix::io::Errno::SRCH))
}

/// Deletes the machines and disks of builds that were killed, and so couldn't.
pub fn forget_left() {
    for machine in bottle_vm::all() {
        let builder = machine.made.as_ref().and_then(|m| m.labels.get(BUILD));
        if builder.is_some() && left(&machine.name) {
            let _ = bottle_vm::delete_now(&machine.name, true);
        }
    }
    for disk in bottle_vm::disk_store().names().unwrap_or_default() {
        if left(&disk) {
            let _ = remove(&disk);
        }
    }
}

/// A build's machine, running, and its disk, of the same name: both deleted when dropped, unless
/// its disk was kept, which ends the machine.
struct Machine<'a> {
    builds: &'a Builds<'a>,
    name: String,
    kept: bool,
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
    fn new(builds: &'a Builds, on: On, gib: u64, network: &Network) -> io::Result<Machine<'a>> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let pid = std::process::id();
        let name = format!("build-{pid}-{}", NEXT.fetch_add(1, Ordering::Relaxed));
        let new = New {
            disks: vec![(name.clone(), "/".into())],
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
        on.make(&name, gib)?;
        if let Err(e) = bottle_vm::make(&name, new) {
            let _ = remove(&name);
            return Err(e);
        }
        known.push(name.clone());
        drop(building);
        let machine = Machine {
            builds,
            name,
            kept: false,
        };
        bottle_vm::start(&machine.name, matches!(network, Network::Direct))?;
        Ok(machine)
    }

    /// Runs `argv` in it, as root (a build's machine has no other user), and what it says said, but
    /// for its stdout if that's to go `into` something. An error unless it exits 0.
    fn run(
        &self,
        argv: &[String],
        env: &BTreeMap<String, String>,
        cwd: Option<&str>,
        into: Option<&mut Vec<u8>>,
    ) -> io::Result<()> {
        let start = Start {
            argv: argv.to_vec(),
            env: env.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            cwd: Some(cwd.unwrap_or("/").into()),
            ..Start::default()
        };
        self.watched(|say| {
            let (_, controls) = channel();
            let (name, mut errors) = (&self.name, Saying(say.0, say.1));
            let status = match into {
                Some(into) => bottle_vm::run(name, start, io::empty(), into, &mut errors, controls),
                None => bottle_vm::run(name, start, io::empty(), say, &mut errors, controls),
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
            bottle_vm::unpack_from(&self.name, dir, tar, say).map_err(|e| self.lost(&e.to_string()))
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
            let done = step(&mut Saying(self.builds.say, &watch));
            ended.store(true, Ordering::Relaxed);
            watching.thread().unpark();
            done
        })
    }

    /// Keeps its disk as `disk`, with `labels`, its machine gone: stopped first, and refused unless
    /// that left the disk clean.
    fn keep(&mut self, disk: &str, labels: BTreeMap<String, String>) -> io::Result<()> {
        bottle_vm::delete_now(&self.name, false)?;
        let store = bottle_vm::disk_store().lock()?;
        if !bottle_disk::clean(&store.existing(&self.name)?)? {
            return Err(other(format!(
                "{}'s disk wasn't left clean: its VM was killed, or crashed",
                self.name
            )));
        }
        store.label(&self.name, labels, &[])?;
        store.rename(&self.name, disk, &disks::in_use()?)?;
        self.kept = true;
        Ok(())
    }

    fn logs(&self) -> String {
        String::from_utf8_lossy(&bottle_vm::logs_of(&self.name).unwrap_or_default()).into_owned()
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
            let status = bottle_vm::run(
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
        self.builds.say.say(said.as_bytes());
    }

    /// Says what became of its requests to the hosts its policy caches, if it made any, from the line
    /// its VM's log has for each.
    fn say_cached(&self) {
        let (hit, kept, passed) = cached(&self.logs());
        if hit + kept + passed > 0 {
            let said = format!(
                "cached hosts: {hit} answered from the cache, {kept} kept, {passed} passed on\n"
            );
            self.builds.say.say(said.as_bytes());
        }
    }
}

impl Drop for Machine<'_> {
    fn drop(&mut self) {
        let mut building = BUILDING.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(building) = building.as_mut() {
            building.retain(|name| *name != self.name);
            // Gone already, if its disk was kept.
            let _ = bottle_vm::delete_now(&self.name, true);
            if !self.kept {
                let _ = remove(&self.name);
            }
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
