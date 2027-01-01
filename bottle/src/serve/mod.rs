//! `bottle serve`: bottle serve, which answers what bottles' machines route to it.
//!
//!     bottle serve --control PATH --service NAME=PATH...
//!
//! bottle-vm decides a bottle's connections itself, by the policy its machine was made with, and
//! gives bottle serve the ones that policy routes here, on a unix socket per service (--service
//! NAME=PATH), each starting with a PROXY header saying which machine it's from and what it was for
//! (proxy.rs). Each socket is one service's, which answers it as the bottle the machine was bound
//! as (service.rs): git (git/: its repos' remotes), messages (messages/: to other bottles), bottles
//! (bottles/: the list of them), ssh (ssh/: to the bottles it may reach) and credentials
//! (credentials/: its credentials' hosts). A connection from a machine no bottle is is dropped.
//!
//! What it answers is what the bottles' records say (bottles::bindings): it reads them as it starts,
//! before it answers anything, and again whenever it's asked to sync. What bottle asks of it comes on
//! --control, a JSON line per request, answered with one: `{"op": "ping"}` (it says the code it runs:
//! a hash of this program), `{"op": "sync"}` (it answers what the records say, and no more: with none
//! left, bottle serve stops), `{"op": "sync", "bottle": NAME}` (that, answered once the bottle's
//! answered, its runner's forward up, or why it isn't), `{"op": "shutdown"}`, and `{"op": "listen",
//! "bottle": NAME}` (what the bottle says to the snapshot address, forwarded down the connection,
//! `{"answer": TEXT}` a line, until it's closed).
//!
//! It also snapshots a thread whose agent has been at rest a while, as bottle pause would, the bottle
//! kept: idle.rs says when, and this asks it, by a timer.
//!
//! For each runner its bottles are on, it forwards its services' sockets there while it answers
//! one or more of them (runner.rs's forward, in a thread of its own), each to a socket here of that
//! runner's own (services/RUNNER/), so a connection is answered only as a bottle bound on the runner
//! it came from: a machine of the same name elsewhere (a thread's old bottle, left on a runner when
//! it was taken over) is none. Once it's stopping it winds
//! up while still taking connections, closing them unanswered (what says it's on its way out), and
//! only then is it gone: what's routed here stops first, then its forwards.

mod bottles;
mod credentials;
mod git;
mod http;
mod messages;
mod proxy;
mod service;
pub(crate) mod ssh;

use std::collections::HashMap;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use bottle_engine::control::{Bind, Remote, Reply, Request};
use bottle_engine::credentials::{Injection, injections_for};
use bottle_engine::idle::{self, Idle};
use bottle_engine::lock::Lock;
use bottle_engine::log::log;
use bottle_engine::machines::LOCAL;
use bottle_engine::peers::Bound;
use bottle_engine::task::{Step, Task, Watcher};
use service::{Caller, Service};

use crate::FAILED;

const USAGE: &str = "serve --control PATH --service NAME=PATH...";
/// How long a routed connection has to say what it is.
const HEADER_TIMEOUT: Duration = Duration::from_secs(10);
/// The longest a relay's read of a bottle's side sleeps before it looks again: macOS can fail to
/// wake one for the stream's end (vm/agent-proto/src/wakeup.rs says how, for bottle-vm's reads).
const RECHECK: Duration = Duration::from_secs(1);
/// The open files bottle serve asks for: two for each flow it carries (the bottle's side and the far
/// end's), and the processes it runs.
const OPEN_FILES: u64 = 65536;

/// A bottle that bottle serve answers: as bind said it, and what's attached to its requests.
#[derive(Debug)]
pub struct Bottle {
    pub bind: Arc<Bind>,
    pub injections: Vec<Injection>,
}

impl Bottle {
    fn from_bind(bind: Bind) -> Result<Bottle, String> {
        // Fail closed: a remote its spec wouldn't make (one pushing to no namespace, say) is refused,
        // as a record's are taken unchecked.
        for served in &bind.repos {
            for remote in &served.remotes {
                Remote::parse(&String::from(remote.clone()))?;
            }
        }
        Ok(Bottle {
            injections: injections_for(&bind.features, &bottle_engine::auth::keychain)?,
            bind: Arc::new(bind),
        })
    }
}

/// What a sync did: why the bottles it couldn't answer weren't, by name, and whether it let go of the
/// last one it answered.
#[derive(Default)]
struct Synced {
    refused: HashMap<String, String>,
    none_left: bool,
}

impl Synced {
    fn log(&self) {
        for (name, why) in &self.refused {
            log!("bottle.daemon", "{name}: not answered: {why}");
        }
    }
}

/// What bottle serve does unasked, or for a bottle, as an operation: nobody waits to be told of it, so
/// what it says is only logged, and what the programs it runs say is too. Nothing cancels it.
pub(crate) fn task() -> Task {
    struct Logged;
    impl Watcher for Logged {
        // It's in the log already.
        fn said(&self, _: &str) {}
        fn began(&self, _: &Step) {}
        fn ended(&self, _: &Step) {}
        fn output(&self, bytes: &[u8]) {
            let said = String::from_utf8_lossy(bytes);
            for line in said.lines().filter(|l| !l.trim().is_empty()) {
                log!("bottle.daemon", "{line}");
            }
        }
    }
    Task::new(Arc::new(Logged), Arc::default())
}

/// Looks for a thread due a snapshot (idle.rs) every tick, among those of the bottles bound, for as
/// long as bottle serve runs. Each is taken in a thread of its own.
fn snapshot_the_idle(server: Arc<Server>) {
    let idle = Arc::new(Idle::default());
    thread::spawn(move || {
        loop {
            thread::sleep(idle::tick());
            for bottle in server.all() {
                if let Some(due) = idle.due(&bottle.bottle) {
                    let idle = idle.clone();
                    thread::spawn(move || idle.snapshot(&task(), &due));
                }
            }
        }
    });
}

/// Copies both ways until the far end is done: the bottle's side (`client`, read, and `back`, its
/// other half, written) and the far end's (`to`, written, and `from`, read). The bottle finishing
/// only half-closes the far end (it may still be answering); the far end finishing ends it all.
/// The bytes each way: up, down.
pub fn relay<W: Write + Send + 'static>(
    mut client: UnixStream,
    mut to: W,
    mut from: impl Read,
    mut back: UnixStream,
) -> (u64, u64) {
    let _ = client.set_read_timeout(Some(RECHECK));
    let sending = thread::spawn(move || {
        let sent = pass(&mut client, &mut to);
        drop(to);
        sent
    });
    let down = pass(&mut from, &mut back);
    let _ = back.shutdown(Shutdown::Both);
    (sending.join().unwrap_or(0), down)
}

/// Passes on what `from` reads as it comes, until it ends: the bytes passed. Not io::copy, whose
/// splice between a socket and a pipe waits to fill its buffer, where ssh waits for each line. A
/// read that times out is read again (see RECHECK), and so is one a signal interrupts, as Linux ends
/// one that can time out for any signal handled.
fn pass(from: &mut impl Read, to: &mut impl Write) -> u64 {
    let mut buf = vec![0; 64 * 1024];
    let mut passed = 0;
    loop {
        match from.read(&mut buf) {
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) => {}
            Ok(0) | Err(_) => return passed,
            Ok(n) => {
                if to.write_all(&buf[..n]).and_then(|()| to.flush()).is_err() {
                    return passed;
                }
                passed += n as u64;
            }
        }
    }
}

/// A service, by its name.
type Route = (String, Arc<dyn Service>);

/// The longest a bottle's bind waits for its runner's forward: more than ssh waits to connect, and
/// less than the command that asked waits for its answer.
const FORWARD_TIMEOUT: Duration = Duration::from_secs(20);

/// A runner's forward: a thread, told to stop by `stop`, and the sockets it forwards there, which
/// are that runner's alone.
struct Forward {
    stop: Arc<AtomicBool>,
    thread: thread::JoinHandle<()>,
    sockets: Vec<PathBuf>,
    reached: Arc<Reached>,
}

/// Whether a runner's forward is up, for who waits for it.
#[derive(Default)]
struct Reached {
    now: Mutex<Now>,
    changed: Condvar,
}

#[derive(Default)]
struct Now {
    up: bool,
    /// How many times it's failed or dropped, and why it last did.
    failed: u64,
    why: String,
}

impl Reached {
    fn say(&self, said: Result<(), String>) {
        let mut now = self.now.lock().unwrap_or_else(|e| e.into_inner());
        now.up = said.is_ok();
        if let Err(why) = said {
            now.failed += 1;
            now.why = why;
        }
        self.changed.notify_all();
    }

    /// Waits until it's up: refused, and why, once it's tried and failed since, or after `most`.
    fn wait(&self, most: Duration) -> Result<(), String> {
        let now = self.now.lock().unwrap_or_else(|e| e.into_inner());
        let failed = now.failed;
        let (now, _) = self
            .changed
            .wait_timeout_while(now, most, |now| !now.up && now.failed == failed)
            .unwrap_or_else(|e| e.into_inner());
        match (now.up, now.why.is_empty()) {
            (true, _) => Ok(()),
            (false, true) => Err(format!("ssh took over {}s", most.as_secs())),
            (false, false) => Err(now.why.clone()),
        }
    }
}

pub struct Server {
    bottles: Mutex<HashMap<String, Arc<Bottle>>>,
    /// Held while it syncs to the records, so it does so once at a time.
    syncing: Mutex<()>,
    /// Who's listening for what each bottle says to the snapshot address: a connection each, by an
    /// id of its own.
    listening: Mutex<HashMap<String, Vec<(u64, UnixStream)>>>,
    forwards: Mutex<HashMap<String, Forward>>,
    /// Each service, by its socket here.
    routes: Mutex<HashMap<PathBuf, Route>>,
    stopping: AtomicBool,
    /// Its wind-up is done: what's left is to go.
    done: AtomicBool,
    control: PathBuf,
    services: Vec<(String, PathBuf)>,
    code: String,
}

impl Server {
    /// Every bottle bound, by name.
    fn all(&self) -> Vec<Arc<Bind>> {
        let mut all: Vec<Arc<Bind>> = self
            .bottles
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .map(|b| b.bind.clone())
            .collect();
        all.sort_by(|a, b| a.bottle.cmp(&b.bottle));
        all
    }

    /// The bottle `machine`, on `runner`, was bound as: a machine of the same name elsewhere (one
    /// left on a runner that was off when its thread was taken over) is none.
    fn bottle_of(&self, machine: &str, runner: &str) -> Option<Arc<Bottle>> {
        self.bottles
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .find(|b| b.bind.machine == machine && b.bind.runner == runner)
            .cloned()
    }

    /// Answers `bottle`, and forwards to its runner, if that isn't under way: refused if it can't
    /// be, why, and then the bottle's answered all the same, as what's here is.
    fn bind(self: &Arc<Self>, bottle: Bottle) -> Result<(), String> {
        let runner = bottle.bind.runner.clone();
        log!(
            "bottle.daemon",
            "{}: bound, machine {} on {runner}",
            bottle.bind.bottle,
            bottle.bind.machine
        );
        self.bottles
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(bottle.bind.bottle.clone(), Arc::new(bottle));
        if runner != LOCAL {
            self.forward(&runner)?;
        }
        Ok(())
    }

    /// Answers what the bottles' records say, and no more: a bottle new to it, or changed, answered
    /// as it is now, its credentials read; one gone, or no longer to be answered, let go of.
    fn sync(self: &Arc<Self>) -> Result<Synced, String> {
        let _syncing = self.syncing.lock().unwrap_or_else(|e| e.into_inner());
        let wanted = bottle_engine::bottles::bindings()?;
        let had: HashMap<String, Arc<Bind>> = self
            .bottles
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(name, b)| (name.clone(), b.bind.clone()))
            .collect();
        let mut synced = Synced::default();
        for name in had.keys() {
            if !wanted.iter().any(|b| b.bottle == *name) {
                synced.none_left = self.release(name);
            }
        }
        for bind in wanted {
            if had.get(&bind.bottle).is_some_and(|b| **b == bind) {
                continue;
            }
            let name = bind.bottle.clone();
            let bound = Bottle::from_bind(bind).and_then(|bottle| self.bind(bottle));
            if let Err(e) = bound {
                synced.refused.insert(name, e);
            }
        }
        synced.none_left &= self
            .bottles
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty();
        Ok(synced)
    }

    /// Waits for `runner` to reach the services here, so a machine there does as soon as it starts.
    fn reached_from(&self, runner: &str) -> Result<(), String> {
        if runner == LOCAL {
            return Ok(());
        }
        let reached = self
            .forwards
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(runner)
            .map(|f| f.reached.clone());
        match reached {
            Some(reached) => reached
                .wait(FORWARD_TIMEOUT)
                .map_err(|why| format!("runner {runner} can't reach it: {why}")),
            None => Err(format!("runner {runner} isn't forwarded to")),
        }
    }

    /// The bottle `name` released; whether there's none left to answer, and so bottle serve's to stop.
    fn release(&self, name: &str) -> bool {
        let released = self
            .bottles
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(name);
        let Some(Bind { runner, .. }) = released.as_deref().map(|b| &*b.bind) else {
            return false;
        };
        log!("bottle.daemon", "{name}: released");
        let still = self
            .bottles
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .any(|b| b.bind.runner == *runner);
        if runner != LOCAL && !still {
            self.end_forward(runner);
        }
        self.bottles
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    }

    /// Forwards its services to `runner`, unless that's under way already: each service's socket
    /// there to one here of that runner's own, so what comes by it is known to be from there. Where
    /// they are there is asked only now, as it's the runner's (its home).
    fn forward(self: &Arc<Self>, runner: &str) -> Result<(), String> {
        let mut all = self.forwards.lock().unwrap_or_else(|e| e.into_inner());
        if all.get(runner).is_some_and(|f| !f.thread.is_finished()) {
            return Ok(());
        }
        let forwards = bottle_engine::runners::get(&task(), runner)?
            .forwards()
            .map_err(|e| format!("runner {runner}: {e}"))?;
        if let Some(old) = all.remove(runner) {
            self.close(&old);
        }
        log!("bottle.daemon", "forwarding to runner {runner}");
        let stop = Arc::new(AtomicBool::new(false));
        let mut sockets = Vec::new();
        let forwards: Vec<String> = forwards
            .iter()
            .filter_map(|pair| {
                let (there, here) = pair.split_once('=')?;
                let (name, service) = self
                    .routes
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(Path::new(here))
                    .cloned()?;
                let socket =
                    bottle_engine::daemon::socket_path(&format!("services/{runner}/{name}.sock"));
                match listen(&socket) {
                    Ok(listener) => {
                        self.accept(listener, service, runner, stop.clone());
                        sockets.push(socket.clone());
                        Some(format!("{there}={}", socket.display()))
                    }
                    Err(e) => {
                        log!("bottle.daemon", "{}: {e}", socket.display());
                        None
                    }
                }
            })
            .collect();
        let (told, name) = (stop.clone(), runner.to_string());
        let reached = Arc::new(Reached::default());
        let says = reached.clone();
        let thread = thread::spawn(move || {
            let gone = || told.load(Ordering::Relaxed);
            let now = |said| says.say(said);
            if let Err(e) =
                bottle_engine::runner::forward_until(&task(), &name, &forwards, &gone, &now)
            {
                log!("bottle.daemon", "forward to runner {name}: {e}");
                says.say(Err(e.to_string()));
            }
        });
        all.insert(
            runner.to_string(),
            Forward {
                stop,
                thread,
                sockets,
                reached,
            },
        );
        Ok(())
    }

    /// Takes the connections to `listener`, `service`'s for machines on `runner`, until `stop`, or
    /// bottle serve's stopping.
    fn accept(
        self: &Arc<Self>,
        listener: UnixListener,
        service: Arc<dyn Service>,
        runner: &str,
        stop: Arc<AtomicBool>,
    ) -> thread::JoinHandle<()> {
        let (server, runner) = (self.clone(), runner.to_string());
        thread::spawn(move || {
            for stream in listener.incoming() {
                if server.stopping.load(Ordering::SeqCst) || stop.load(Ordering::Relaxed) {
                    break;
                }
                if let Ok(stream) = stream {
                    let (server, service, runner) =
                        (server.clone(), service.clone(), runner.clone());
                    thread::spawn(move || server.routed(service.as_ref(), stream, &runner));
                }
            }
        })
    }

    /// A forward's sockets, closed: their loops woken to see they're done, and gone.
    fn close(&self, forward: &Forward) {
        forward.stop.store(true, Ordering::Relaxed);
        for socket in &forward.sockets {
            let _ = UnixStream::connect(socket);
            let _ = fs::remove_file(socket);
        }
    }

    fn end_forward(&self, runner: &str) {
        let forward = self
            .forwards
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(runner);
        if let Some(forward) = forward {
            log!("bottle.daemon", "no longer forwarding to runner {runner}");
            self.close(&forward);
            let _ = forward.thread.join();
        }
    }

    fn stop(&self) {
        if !self.stopping.swap(true, Ordering::SeqCst) {
            // Woken, its control socket's loop starts its wind-up.
            let _ = UnixStream::connect(&self.control);
        }
    }

    /// Answers one request on the control socket; closed unanswered once it's stopping.
    fn control(self: &Arc<Self>, stream: UnixStream) {
        let mut line = String::new();
        let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
        if BufReader::new(&stream).read_line(&mut line).unwrap_or(0) == 0
            || self.stopping.load(Ordering::SeqCst)
        {
            return;
        }
        let reply = match serde_json::from_str::<Request>(&line) {
            Err(e) => Reply::refused(format!("not a request: {e}")),
            Ok(message) => match message {
                Request::Ping => Reply {
                    code: Some(self.code.clone()),
                    ..Reply::ok()
                },
                Request::Sync { bottle } => match self.sync() {
                    Err(e) => Reply::refused(format!("couldn't read the bottles to answer: {e}")),
                    Ok(synced) => {
                        synced.log();
                        let reply = match bottle {
                            None => Reply::ok(),
                            Some(name) => self.answered(&name, &synced),
                        };
                        if synced.none_left {
                            // Answered first, as a shutdown is: the wind-up may end this process
                            // before an answer after it is written.
                            let reply = serde_json::to_string(&reply).expect("a reply is JSON");
                            let _ = (&stream).write_all(format!("{reply}\n").as_bytes());
                            log!("bottle.daemon", "no bottle left to answer: stopping");
                            self.stop();
                            return;
                        }
                        reply
                    }
                },
                Request::Shutdown => {
                    log!("bottle.daemon", "shutdown requested");
                    // Answered first: the wind-up closes what comes after unanswered.
                    let _ = (&stream).write_all(b"{\"ok\": true}\n");
                    self.stop();
                    return;
                }
                Request::Listen { bottle } => return self.listen(&bottle, stream),
            },
        };
        let reply = serde_json::to_string(&reply).expect("a reply is JSON");
        let _ = (&stream).write_all(format!("{reply}\n").as_bytes());
    }

    /// Whether bottle `name` is answered, once `synced`, its runner's forward up: why not, if it isn't.
    fn answered(&self, name: &str, synced: &Synced) -> Reply {
        if let Some(why) = synced.refused.get(name) {
            return Reply::refused(format!("bottle serve can't answer {name}: {why}"));
        }
        let runner = self
            .bottles
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(name)
            .map(|b| b.bind.runner.clone());
        let Some(runner) = runner else {
            return Reply::refused(format!(
                "{name} isn't to be answered: its record says it's stopped, broken, gone, or on a \
                 runner that's detached"
            ));
        };
        match self.reached_from(&runner) {
            Ok(()) => Reply::ok(),
            Err(e) => Reply::refused(e),
        }
    }

    /// Forwards what `bottle` says to the snapshot address down `stream` until whoever listens
    /// closes it (or goes): nothing's kept of it after.
    fn listen(&self, bottle: &str, stream: UnixStream) {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let Ok(writer) = stream.try_clone() else {
            return;
        };
        let _ = (&stream).write_all(b"{\"ok\": true}\n");
        self.listening
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(bottle.to_string())
            .or_default()
            .push((id, writer));
        log!("bottle.daemon", "{bottle}: listened to");
        // Nothing more comes from the listener: a read ends when it closes.
        let _ = stream.set_read_timeout(None);
        let _ = (&stream).read(&mut [0u8; 64]);
        let mut listening = self.listening.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(those) = listening.get_mut(bottle) {
            those.retain(|(i, _)| *i != id);
            if those.is_empty() {
                listening.remove(bottle);
            }
        }
    }

    /// A connection routed to `service`'s socket: answered by it as the bottle its header says it's
    /// from, or dropped; a line in the log for each: who, where, to what, how it ended, the bytes
    /// each way, and how long it took.
    fn routed(self: &Arc<Self>, service: &dyn Service, mut stream: UnixStream, runner: &str) {
        let _ = stream.set_read_timeout(Some(HEADER_TIMEOUT));
        let header = match proxy::read(&mut stream) {
            Ok(header) => header,
            Err(e) => {
                log!("bottle.services", "services: refused a connection: {e}");
                return;
            }
        };
        let _ = stream.set_read_timeout(None);
        let target = format!(
            "{}:{}{}",
            header.address,
            header.port,
            header
                .name
                .as_ref()
                .map_or(String::new(), |n| format!(" ({n})"))
        );
        let Some(bottle) = header
            .machine
            .as_deref()
            .and_then(|m| self.bottle_of(m, runner))
        else {
            log!(
                "bottle.services",
                "services: refused {target} from {} on {runner}, which no bottle here is",
                header.machine.as_deref().unwrap_or("None")
            );
            return;
        };
        let started = Instant::now();
        let caller = Caller {
            bottle: &bottle,
            header: &header,
            bound: self.as_ref(),
        };
        let flow = service.serve(&caller, stream);
        let target = if flow.injected {
            format!("{target} +credential")
        } else {
            target
        };
        log!(
            "bottle.egress",
            "{} {target} -> {} {}{} up={} down={} {:.2}s",
            bottle.bind.bottle,
            flow.to,
            flow.outcome,
            flow.status.map_or(String::new(), |s| format!(" {s}")),
            flow.up,
            flow.down,
            started.elapsed().as_secs_f64()
        );
    }
}

impl Bound for Server {
    fn bound(&self, name: &str) -> Option<Arc<Bind>> {
        self.bottles
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(name)
            .map(|b| b.bind.clone())
    }

    fn answer(&self, name: &str, text: &str) -> bool {
        let line = serde_json::to_string(&bottle_engine::control::Answer {
            answer: text.to_string(),
        })
        .expect("an answer is JSON")
            + "\n";
        let mut listening = self.listening.lock().unwrap_or_else(|e| e.into_inner());
        let Some(those) = listening.get_mut(name) else {
            return false;
        };
        // One gone without closing (a write fails) is no listener.
        those.retain(|(_, s)| (&*s).write_all(line.as_bytes()).is_ok());
        !those.is_empty()
    }
}

/// The service named `name` (the name of a --service), if there's one; `git`, the git service.
fn service_named(name: &str, git: &git::Git) -> Option<Box<dyn Service>> {
    Some(match name {
        "git" => Box::new(git.clone()),
        "messages" => Box::new(messages::Messages),
        "bottles" => Box::new(bottles::Bottles),
        "ssh" => Box::new(ssh::Ssh),
        "credentials" => Box::new(credentials::Credentials),
        _ => return None,
    })
}

/// Listens at `path`, its owner alone let in, anything there before gone first.
fn listen(path: &Path) -> io::Result<UnixListener> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    let _ = fs::remove_file(path);
    let listener = UnixListener::bind(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

/// Raises this process's limit on open files towards OPEN_FILES, as far as the system lets it.
fn raise_open_files() -> u64 {
    use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
    let limit = getrlimit(Resource::Nofile);
    // None is unlimited.
    let soft = limit.current.unwrap_or(u64::MAX);
    raised(soft, limit.maximum, |soft| {
        let wanted = Rlimit {
            current: Some(soft),
            ..limit
        };
        setrlimit(Resource::Nofile, wanted).is_ok()
    })
}

/// The limit on open files raised from `soft` towards OPEN_FILES, by `set`, which says whether the
/// system took it: no higher than `hard` (None: unlimited), and never lowered.
fn raised(soft: u64, hard: Option<u64>, mut set: impl FnMut(u64) -> bool) -> u64 {
    let mut target = hard.map_or(OPEN_FILES, |h| OPEN_FILES.min(h));
    // macOS refuses more than kern.maxfilesperproc, whatever the hard limit says.
    while target > soft {
        if set(target) {
            return target;
        }
        target /= 2;
    }
    soft
}

pub fn main(args: impl Iterator<Item = String>) -> ExitCode {
    let mut args = args.peekable();
    let (mut control, mut services) = (None, Vec::new());
    while let Some(arg) = args.next() {
        match (arg.as_str(), args.peek().cloned()) {
            ("--control", Some(path)) => {
                control = Some(PathBuf::from(path));
                args.next();
            }
            ("--service", Some(service)) => {
                let Some((name, path)) = service.split_once('=') else {
                    return crate::usage_error(USAGE);
                };
                services.push((name.to_string(), PathBuf::from(path)));
                args.next();
            }
            _ => return crate::usage_error(USAGE),
        }
    }
    let Some(control) = control else {
        return crate::usage_error(USAGE);
    };
    match run(control, services) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            log!("bottle.daemon", "bottle serve failed: {e}");
            eprintln!("bottle: error: {e}");
            ExitCode::from(FAILED)
        }
    }
}

/// Once its control socket is gone or another's, nobody can reach this bottle serve to stop it, so
/// it exits: its home was deleted (a test's, when the test that started it is done), or another
/// took its place. It exits at once, without its wind-up, which would delete the service sockets
/// that may be the other one's now.
fn orphaned_exits(control: PathBuf) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let id = |m: fs::Metadata| (m.dev(), m.ino());
    let bound = id(fs::symlink_metadata(&control)?);
    thread::spawn(move || {
        loop {
            thread::sleep(Duration::from_secs(1));
            let now = fs::symlink_metadata(&control).map(id);
            if now.as_ref().ok() != Some(&bound) {
                log!(
                    "bottle.daemon",
                    "bottle serve {}: {} is gone or another's; exiting",
                    std::process::id(),
                    control.display()
                );
                std::process::exit(0);
            }
        }
    });
    Ok(())
}

fn run(control: PathBuf, services: Vec<(String, PathBuf)>) -> io::Result<()> {
    log!("bottle.daemon", "open files: up to {}", raise_open_files());
    if let Some(dir) = control.parent() {
        bottle_engine::store::private_dir(dir)?;
    }
    // Held for as long as this runs, so there's only ever one: another started meanwhile, by
    // whatever, leaves before it touches a socket. One that's winding up holds it a moment after
    // its control socket's gone, so that's waited for.
    let serving = Lock::at(control.with_extension("lock"));
    let deadline = Instant::now() + Duration::from_secs(5);
    let _serving = loop {
        if let Some(held) = serving.try_take("serving").map_err(io::Error::other)? {
            break held;
        }
        if UnixStream::connect(&control).is_ok() || Instant::now() > deadline {
            log!(
                "bottle.daemon",
                "another bottle serve is already running; exiting"
            );
            return Ok(());
        }
        thread::sleep(Duration::from_millis(50));
    };
    if control.exists() {
        // Left over from one that died.
        fs::remove_file(&control)?;
    }
    let server = Arc::new(Server {
        bottles: Mutex::new(HashMap::new()),
        syncing: Mutex::new(()),
        listening: Mutex::new(HashMap::new()),
        forwards: Mutex::new(HashMap::new()),
        routes: Mutex::new(HashMap::new()),
        stopping: AtomicBool::new(false),
        done: AtomicBool::new(false),
        control: control.clone(),
        services: services.clone(),
        code: bottle_engine::control::code(),
    });
    snapshot_the_idle(server.clone());
    let mut routed = Vec::new();
    let git = git::Git::default();
    for (name, path) in &services {
        let service: Arc<dyn Service> = service_named(name, &git)
            .ok_or_else(|| io::Error::other(format!("no service {name}")))?
            .into();
        let listener = listen(path)?;
        server
            .routes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(path.clone(), (name.clone(), service.clone()));
        routed.push(server.accept(listener, service, LOCAL, Arc::new(AtomicBool::new(false))));
    }
    let paths: Vec<String> = services
        .iter()
        .map(|(_, p)| p.display().to_string())
        .collect();
    log!(
        "bottle.daemon",
        "services listening on {}",
        paths.join(", ")
    );
    let listener = listen(&control)?;
    log!(
        "bottle.daemon",
        "bottle serve {} listening on {}",
        std::process::id(),
        control.display()
    );
    // Before answering anyone, what's asked of it meanwhile waiting: whoever started it may be about
    // to use a bottle whose machine is running, and what it routes here must find it answered.
    match server.sync() {
        Ok(synced) => synced.log(),
        Err(e) => log!("bottle.daemon", "couldn't read the bottles to answer: {e}"),
    }
    orphaned_exits(control.clone())?;
    let mut winding = None;
    for stream in listener.incoming() {
        if server.done.load(Ordering::SeqCst) {
            break;
        }
        if server.stopping.load(Ordering::SeqCst) && winding.is_none() {
            let server = server.clone();
            winding = Some(thread::spawn(move || {
                // What's routed here stops first; then its forwards, what they'd carry having
                // nowhere to go.
                for (_, path) in &server.services {
                    let _ = fs::remove_file(path);
                }
                let runners: Vec<String> = server
                    .forwards
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .keys()
                    .cloned()
                    .collect();
                for runner in runners {
                    server.end_forward(&runner);
                }
                log!(
                    "bottle.daemon",
                    "bottle serve {} stopped",
                    std::process::id()
                );
                server.done.store(true, Ordering::SeqCst);
                let _ = UnixStream::connect(&server.control);
            }));
        }
        if let Ok(stream) = stream {
            let server = server.clone();
            thread::spawn(move || server.control(stream));
        }
    }
    // The service sockets' loops go with this process.
    drop(routed);
    let _ = fs::remove_file(&control);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_limit_on_open_files_is_raised_as_far_as_its_let() {
        let mut set = Vec::new();
        assert_eq!(
            raised(256, None, |n| {
                set.push(n);
                true
            }),
            OPEN_FILES
        );
        assert_eq!(set, [OPEN_FILES]);
        assert_eq!(raised(256, Some(4096), |_| true), 4096);
        // macOS: an unlimited hard limit, and kern.maxfilesperproc below what's asked for.
        assert_eq!(raised(256, None, |n| n <= 24576), 16384);
        assert_eq!(raised(100_000, None, |_| panic!("never lowered")), 100_000);
    }

    #[test]
    fn a_read_a_signal_interrupts_is_read_again() {
        struct Interrupted(u32);
        impl Read for Interrupted {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.0 += 1;
                match self.0 {
                    1 => Err(io::ErrorKind::Interrupted.into()),
                    2 => (&b"late"[..]).read(buf),
                    _ => Ok(0),
                }
            }
        }
        let mut got = Vec::new();
        assert_eq!(pass(&mut Interrupted(0), &mut got), 4);
        assert_eq!(got, b"late");
    }

    #[test]
    fn a_relay_outlasts_a_bottle_thats_quiet_for_longer_than_a_read_waits() {
        let (mut bottle, client) = UnixStream::pair().unwrap();
        let (to, mut far) = UnixStream::pair().unwrap();
        let (back, from) = (client.try_clone().unwrap(), to.try_clone().unwrap());
        let relaying = thread::spawn(move || relay(client, to, from, back));
        thread::sleep(RECHECK + Duration::from_millis(300));
        bottle.write_all(b"late").unwrap();
        let mut got = [0; 4];
        far.read_exact(&mut got).unwrap();
        assert_eq!(&got, b"late");
        far.write_all(b"answer").unwrap();
        drop(far);
        let mut answer = Vec::new();
        bottle.read_to_end(&mut answer).unwrap();
        assert_eq!(answer, b"answer");
        assert_eq!(relaying.join().unwrap(), (4, 6));
    }
}
