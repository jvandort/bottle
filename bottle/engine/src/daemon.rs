//! bottle serve, as bottle talks to it: on its control socket in bottle's home, a JSON line per
//! request (serve/mod.rs says what it answers). bind() has it answer a bottle's machine (starting it,
//! if it isn't running), release() stops that, and start() and stop() are `bottle serve start` and
//! `stop`. bottle-vm decides a bottle's connections itself, by the policy its machine was made with
//! (services::network), and gives bottle serve the ones that policy routes to it, on a socket per
//! service (services_sockets).
//!
//! A bind says all bottle serve needs of a bottle (its machine, runner, repos, features,
//! permissions, labels and ssh grants, and what to forward to its runner: control.rs), so bottle
//! serve reads no record of bottle's; when it starts, it's given the bottles whose machines are
//! running, to answer before anyone else: what its caller's restore says (Serve::new). A command finds it running this
//! program, or restarts it first: one running another may not know what's asked of it.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, ErrorKind, Write};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::control::{Bind, Reply, Request};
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

/// What bottle serve is to answer as it starts: every bottle there is to answer.
pub type Restore = fn(&Task) -> Result<Vec<Bind>, String>;

/// bottle serve, as a command talks to it: whether the command has seen it running this program
/// (asked once a command, see ensure_current), and what a bottle serve it starts is to answer first
/// (`restore`). Made by each command, as part of what it knows of bottles (bottles::Known), or for
/// `bottle serve start`.
pub struct Serve {
    current: Cell<bool>,
    task: Task,
    restore: Restore,
}

impl Serve {
    pub fn new(task: &Task, restore: Restore) -> Serve {
        Serve {
            current: Cell::new(false),
            task: task.clone(),
            restore,
        }
    }

    /// Have bottle serve answer a bottle's machine, starting bottle serve if it isn't running. Its
    /// credentials are read as it's bound: a login reaches a bottle when it's next started, or when
    /// bottle serve is.
    pub fn bind(&self, bind: Bind) -> Result<(), String> {
        self.request(&Request::Bind(Box::new(bind)), true)
            .map(|_| ())
    }

    /// Stop answering `bottle`'s machine, if bottle serve is running at all.
    pub fn release(&self, bottle: &str) -> Result<(), String> {
        let release = Request::Release {
            bottle: bottle.into(),
        };
        self.request(&release, false).map(|_| ())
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
            restore: self.restore,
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
        start_daemon(&held, &self.task, self.restore)?;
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
            start_daemon(&held, &self.task, self.restore)?;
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
            Request::Bind(_) => "bind",
            Request::Release { .. } => "release",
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
/// like, and what it's to be given on stdin: the bottles to answer (restore).
pub fn command(task: &Task, restore: Restore) -> Result<(Command, String), String> {
    let restore: Vec<Request> = restore(task)?
        .into_iter()
        .map(|bind| Request::Bind(Box::new(bind)))
        .collect();
    let restore = serde_json::to_string(&restore).unwrap();
    let mut command = Command::new(crate::machines::me());
    command
        .args(["serve", "--control"])
        .arg(control())
        .arg("--restore");
    for (name, path) in services_sockets() {
        command
            .arg("--service")
            .arg(format!("{name}={}", path.display()));
    }
    command
        .env("BOTTLE_HOME", crate::home())
        .env("BOTTLE_FEATURES", crate::features::dir())
        .env("BOTTLE_RUNNER", crate::machines::binary())
        .stdin(Stdio::piped());
    Ok((command, restore))
}

/// bottle serve started, to outlive this process: in a session of its own and in / (a machine's
/// directory may be deleted while it runs, and then every git it runs fails), its output in its log.
fn launch(_: &Held, task: &Task, restore: Restore) -> Result<(), String> {
    let (mut command, restore) = command(task, restore)?;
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
    let mut child = command.spawn().map_err(|e| format!("bottle serve: {e}"))?;
    let mut stdin = child.stdin.take().unwrap();
    let _ = stdin.write_all(restore.as_bytes());
    Ok(())
}

fn start_daemon(held: &Held, task: &Task, restore: Restore) -> Result<(), String> {
    crate::log::log!("daemon", "starting bottle serve");
    launch(held, task, restore)?;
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
