//! bottle serve, as bottle talks to it: on its control socket in bottle's home, a JSON line per
//! request (serve/mod.rs says what it answers). sync() has it answer what the bottles' records say,
//! and waits until it does (starting it, if it isn't running, for a bottle to answer), tell() asks the
//! same without waiting, and start() and stop() are `bottle serve start` and `stop`. bottle-vm
//! decides a bottle's connections itself, by the policy its machine was made with
//! (services::network), and gives bottle serve the ones that policy routes to it, on a socket per
//! service (services_sockets).
//!
//! What bottle serve answers is what the records say (bottles::bindings): it reads them as it starts,
//! and again as it's asked to sync, so whoever changes a record of what's to be answered asks it to
//! sync after. A command finds it running this program, or restarts it first: one running another may
//! not know what's asked of it.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, ErrorKind, Write};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::control::{Reply, Request};
use crate::lock::{Held, Lock};
use crate::task::Task;

const START_TIMEOUT: Duration = Duration::from_secs(5);
/// macOS caps Unix socket paths at 104 bytes.
const MAX_SOCKET_PATH: usize = 100;
/// Its log, in bottle's home.
const LOG: &str = "serve";
/// What it serves, each on a socket of its own, which a machine's routes name (services::network).
const SERVICES: [&str; 5] = ["git", "messages", "bottles", "ssh", "credentials"];

pub fn socket_path(name: &str) -> PathBuf {
    let path = crate::home().join(name);
    if path.as_os_str().len() <= MAX_SOCKET_PATH {
        return path;
    }
    // A deep home: a short per-user directory instead, keyed by where it would have been.
    let key: String = Sha256::digest(path.as_os_str().as_encoded_bytes())[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let uid = rustix::process::getuid().as_raw();
    PathBuf::from(format!("/tmp/bottle-{uid}/{key}.sock"))
}

fn control() -> PathBuf {
    socket_path("serve.sock")
}

/// Where bottle serve answers what machines route to it, by service (services::Service): git,
/// messages, bottles, ssh and credentials, a socket each.
pub fn services_sockets() -> BTreeMap<String, PathBuf> {
    SERVICES
        .iter()
        .map(|name| {
            (
                name.to_string(),
                socket_path(&format!("services/{name}.sock")),
            )
        })
        .collect()
}

/// bottle serve's log.
pub fn log_path() -> PathBuf {
    crate::log::path(LOG)
}

/// This program, by a hash of it: what bottle serve says it's running when asked (ping).
pub fn code_hash() -> String {
    crate::control::code()
}

/// bottle serve, as a command talks to it: whether the command has seen it running this program
/// (asked once a command, see ensure_current). Made by each command, as part of what it knows of
/// bottles (bottles::Known), or for `bottle serve start`.
pub struct Serve {
    current: Cell<bool>,
    task: Task,
}

impl Serve {
    pub fn new(task: &Task) -> Serve {
        Serve {
            current: Cell::new(false),
            task: task.clone(),
        }
    }

    /// Have bottle serve answer what the bottles' records say, and wait until it does. With
    /// `bottle`, bottle serve is started if it isn't running, and this waits until it answers that
    /// bottle, its runner's forward up, or says why it doesn't. Without, bottle serve that isn't
    /// running is left so: the next one reads the records as it starts. A bottle's credentials are
    /// read as it's first answered: a login reaches a bottle when it's next started, or when bottle
    /// serve is.
    pub fn sync(&self, bottle: Option<&str>) -> Result<(), String> {
        let sync = Request::Sync {
            bottle: bottle.map(String::from),
        };
        self.request(&sync, bottle.is_some()).map(|_| ())
    }

    /// As sync for `bottle`, without waiting for it: what's slow of answering it (its runner's forward)
    /// is under way while this goes on.
    pub fn tell(&self, bottle: &str) -> Result<(), String> {
        self.ensure_current()?;
        let sync = Request::Sync {
            bottle: Some(bottle.into()),
        };
        match UnixStream::connect(control()) {
            Ok(stream) => {
                let line = format!("{}\n", serde_json::to_string(&sync).unwrap());
                let _ = (&stream).write_all(line.as_bytes());
                Ok(())
            }
            // Started, it reads the records as it starts.
            Err(_) => self.up().map(|_| ()),
        }
    }

    /// What `bottle` says to the snapshot address, from now until the Listening is dropped, starting
    /// bottle serve if it isn't running (and binding the bottle, as it starts, if its machine runs).
    pub fn listen(&self, bottle: &str) -> Result<Listening, String> {
        self.request(&Request::Ping, true)?;
        let path = control();
        let stream = UnixStream::connect(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let listen = Request::Listen {
            bottle: bottle.into(),
        };
        (&stream)
            .write_all(format!("{}\n", serde_json::to_string(&listen).unwrap()).as_bytes())
            .map_err(|e| format!("bottle serve: {e}"))?;
        let mut listening = Listening {
            reader: BufReader::new(stream),
            line: String::new(),
        };
        let said = listening.line(DEFAULT_TIMEOUT)?;
        match said.and_then(|line| serde_json::from_str::<Reply>(&line).ok()) {
            Some(reply) if reply.ok => Ok(listening),
            _ => Err("bottle serve didn't listen for the bottle's answer".into()),
        }
    }

    /// The same, for what undoes what it was for.
    pub fn undoing(&self) -> Serve {
        Serve {
            current: self.current.clone(),
            task: self.task.undoing(),
        }
    }

    /// Start bottle serve in the background. False if it was already running this program.
    pub fn start(&self) -> Result<bool, String> {
        let started = self.up()?;
        self.current.set(true);
        Ok(started)
    }

    /// bottle serve running this program: started if it isn't running, or restarted if it runs
    /// another, under the lock on changing it, and looked at once that's held, as another command
    /// may have started it meanwhile. Whether it was started.
    fn up(&self) -> Result<bool, String> {
        let held = changing(&self.task)?;
        match send(&Request::Ping, DEFAULT_TIMEOUT) {
            Ok(reply) if reply.code.as_deref() == Some(code_hash().as_str()) => return Ok(false),
            Ok(_) => {
                crate::task::say!(
                    self.task,
                    "daemon",
                    "bottle: bottle serve was running other code; restarting it"
                );
                stop_now(&held)?;
            }
            // On its way out: this one starts once it's gone.
            Err(Failure::Closed) => wait_gone(),
            Err(Failure::NotRunning) => {}
            Err(Failure::Other(e)) => return Err(e),
        }
        start_daemon(&held)?;
        Ok(true)
    }
}

/// Held by whoever starts or stops bottle serve, from looking at it until it's up or gone, so that
/// two commands don't each start one, or stop the one the other just started.
fn changing(task: &Task) -> Result<Held, String> {
    let lock = Lock::at(crate::home().join("serve-changing.lock"));
    lock.take(task, "starting or stopping bottle serve", |_| {})
}

/// Listening to what a bottle says to the snapshot address (Serve::listen); done when it's dropped.
pub struct Listening {
    reader: BufReader<UnixStream>,
    /// A line read but not yet whole.
    line: String,
}

impl Listening {
    /// The next answer, if one comes within `wait`.
    pub fn next(&mut self, wait: Duration) -> Result<Option<String>, String> {
        let Some(line) = self.line(wait)? else {
            return Ok(None);
        };
        serde_json::from_str::<crate::control::Answer>(&line)
            .map(|a| Some(a.answer))
            .map_err(|e| format!("bottle serve said {line:?}: {e}"))
    }

    /// The next whole line, if one comes within `wait`; a part is kept for the next call.
    fn line(&mut self, wait: Duration) -> Result<Option<String>, String> {
        let _ = self.reader.get_ref().set_read_timeout(Some(wait));
        match self.reader.read_line(&mut self.line) {
            Ok(0) => Err(format!(
                "bottle serve stopped listening for the bottle's answer; see {}",
                log_path().display()
            )),
            Ok(_) if self.line.ends_with('\n') => Ok(Some(std::mem::take(&mut self.line))),
            Ok(_) => Ok(None),
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) =>
            {
                Ok(None)
            }
            Err(e) => Err(format!("bottle serve: {e}")),
        }
    }
}

/// Stop bottle serve and every egress it serves, and wait for it to be gone, so a command after
/// finds none. False if it wasn't running.
pub fn stop(task: &Task) -> Result<bool, String> {
    stop_now(&changing(task)?)
}

/// As stop, with the lock on changing bottle serve held.
fn stop_now(_: &Held) -> Result<bool, String> {
    crate::log::log!("daemon", "asking bottle serve to stop");
    let reply = match send(&Request::Shutdown, DEFAULT_TIMEOUT) {
        Err(Failure::NotRunning) => return Ok(false),
        // On its way out already.
        Err(Failure::Closed) => {
            wait_gone();
            return Ok(true);
        }
        Err(Failure::Other(e)) => return Err(e),
        Ok(reply) => reply,
    };
    if !reply.ok {
        let error = reply.error.as_deref().unwrap_or("shutdown failed");
        return Err(format!("bottle serve: {error}"));
    }
    wait_gone();
    Ok(true)
}

/// bottle serve running this program, if it's running: one running another is restarted first.
/// Running bottles keep their tokens, and the new bottle serve binds them again as it starts, so
/// they lose only the connections they open in between. Returns whether it restarted it.
impl Serve {
    fn ensure_current(&self) -> Result<bool, String> {
        if self.current.get() {
            return Ok(false);
        }
        let reply = match send(&Request::Ping, DEFAULT_TIMEOUT) {
            Err(Failure::NotRunning) => return Ok(false), // not running: whoever starts it starts this one
            Err(Failure::Closed) => {
                wait_gone(); // on its way out: whoever starts it next starts this one
                return Ok(false);
            }
            Err(Failure::Other(e)) => return Err(e),
            Ok(reply) => reply,
        };
        self.current.set(true);
        if reply.code.as_deref() == Some(code_hash().as_str()) {
            return Ok(false);
        }
        self.up()
    }

    /// Restart bottle serve with this program, or start it if it isn't running, unless `if_running`.
    /// Running bottles lose only the connections they open in between, as ensure_current says.
    /// Whether it was running.
    pub fn restart(&self, if_running: bool) -> Result<bool, String> {
        let held = changing(&self.task)?;
        let was = stop_now(&held)?;
        if was || !if_running {
            start_daemon(&held)?;
            self.current.set(true);
        }
        Ok(was)
    }
}

/// Until the bottle serve that's stopping is gone, or would the new one find it and leave. Until
/// then it answers, or, winding up, takes a connection and closes it unanswered.
fn wait_gone() {
    let deadline = Instant::now() + START_TIMEOUT;
    while Instant::now() < deadline {
        if let Err(Failure::NotRunning) = send(&Request::Ping, DEFAULT_TIMEOUT) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

impl Serve {
    fn request(&self, message: &Request, start: bool) -> Result<Reply, String> {
        self.ensure_current()?;
        let op = match message {
            Request::Ping => "ping",
            Request::Sync { .. } => "sync",
            Request::Shutdown => "shutdown",
            Request::Listen { .. } => "listen",
        };
        let reply = match send(message, DEFAULT_TIMEOUT) {
            Err(Failure::NotRunning) if !start => return Ok(Reply::ok()),
            Err(Failure::NotRunning) => {
                self.up()?;
                send(message, DEFAULT_TIMEOUT)
            }
            other => other,
        };
        let reply = match reply {
            Ok(reply) => reply,
            Err(Failure::Closed) => {
                return Err(format!(
                    "bottle serve closed the connection without answering {op}: is it stopping? See {}",
                    log_path().display()
                ));
            }
            Err(Failure::NotRunning) => {
                return Err(format!(
                    "bottle serve didn't start; see {}",
                    log_path().display()
                ));
            }
            Err(Failure::Other(e)) => return Err(e),
        };
        if !reply.ok {
            let error = reply.error.as_deref().unwrap_or("request failed");
            return Err(format!("bottle serve: {error}"));
        }
        Ok(reply)
    }
}

enum Failure {
    /// No socket, or nothing listening on it.
    NotRunning,
    /// It took the connection and closed it unanswered: what one winding up does.
    Closed,
    Other(String),
}

fn send(message: &Request, timeout: Duration) -> Result<Reply, Failure> {
    let path = control();
    let stream = UnixStream::connect(&path).map_err(|e| match e.kind() {
        ErrorKind::NotFound | ErrorKind::ConnectionRefused => Failure::NotRunning,
        _ => Failure::Other(format!("{}: {e}", path.display())),
    })?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let closed = |e: io::Error| match e.kind() {
        ErrorKind::BrokenPipe | ErrorKind::ConnectionReset => Failure::Closed,
        _ => Failure::Other(format!("bottle serve: {e}")),
    };
    (&stream)
        .write_all(format!("{}\n", serde_json::to_string(message).unwrap()).as_bytes())
        .map_err(closed)?;
    let mut line = String::new();
    BufReader::new(&stream)
        .read_line(&mut line)
        .map_err(closed)?;
    if line.is_empty() {
        return Err(Failure::Closed);
    }
    serde_json::from_str(&line)
        .map_err(|e| Failure::Other(format!("bottle serve said {line:?}: {e}")))
}

/// bottle serve, this program's `serve`, on bottle serve's sockets, for whoever asks to run as they
/// like.
pub fn command() -> Command {
    let mut command = Command::new(crate::me());
    command.args(["serve", "--control"]).arg(control());
    for (name, path) in services_sockets() {
        command
            .arg("--service")
            .arg(format!("{name}={}", path.display()));
    }
    command
        .env("BOTTLE_HOME", crate::home())
        .env("BOTTLE_FEATURES", crate::features::dir())
        .env("BOTTLE_RUNNER", crate::machines::binary())
        .stdin(Stdio::null());
    command
}

/// bottle serve started, to outlive this process: in a session of its own and in / (a machine's
/// directory may be deleted while it runs, and then every git it runs fails), its output in its log.
fn launch(_: &Held) -> Result<(), String> {
    let mut command = command();
    let log = crate::log::open(LOG).map_err(|e| format!("{}: {e}", log_path().display()))?;
    command
        .stdout(log.try_clone().map_err(|e| e.to_string())?)
        .stderr(log)
        .current_dir(Path::new("/"));
    // SAFETY: setsid, a system call with no allocation, and all the child does before it
    // execs.
    unsafe {
        command.pre_exec(|| {
            let _ = rustix::process::setsid();
            Ok(())
        });
    }
    command.spawn().map_err(|e| format!("bottle serve: {e}"))?;
    Ok(())
}

fn start_daemon(held: &Held) -> Result<(), String> {
    crate::log::log!("daemon", "starting bottle serve");
    launch(held)?;
    let deadline = Instant::now() + START_TIMEOUT;
    while Instant::now() < deadline {
        match send(&Request::Ping, DEFAULT_TIMEOUT) {
            Err(Failure::NotRunning) => std::thread::sleep(Duration::from_millis(50)),
            _ => return Ok(()),
        }
    }
    Err(format!(
        "bottle serve didn't start; see {}",
        log_path().display()
    ))
}

/// bottle serve, as bottle's unit tests have it: what it was told, and nothing started.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::tempdir;

    #[test]
    fn its_sockets_are_in_bottles_home_or_short_for_a_deep_one() {
        let env = tempdir::isolated();
        assert_eq!(control(), env.home().join("serve.sock"));
        assert_eq!(
            services_sockets()["ssh"],
            env.home().join("services/ssh.sock")
        );
        let deep = format!("/Users/me/{}", "x".repeat(120));
        tempdir::set(&env, "BOTTLE_HOME", &deep);
        let path = control().display().to_string();
        let uid = rustix::process::getuid().as_raw();
        assert!(
            path.len() <= MAX_SOCKET_PATH && path.starts_with(&format!("/tmp/bottle-{uid}/")),
            "{path}"
        );
    }
}
