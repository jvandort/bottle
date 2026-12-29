//! What bottle is doing, on your terminal, while it takes a while: a line for each step of making,
//! starting or resuming a bottle, with how long it's taken so far, and then how long it took.
//!
//!     Creating bottle app-1a2b3c4d-fix-it...
//!       Creating its machine... 0.3s
//!       Starting its machine... 4s
//!
//! Only on a terminal: a script's stderr has nothing of it. Either way each step is timed, so it's in
//! bottle.log when the command was slow (timing.rs).

use std::io::{IsTerminal, Write};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use bottle_engine::task::{Step, Watcher};

/// This terminal's stderr, told of what's being done: what's said, and what programs say, as it is,
/// and one step at a time on a line of its own. A step within another isn't shown, nor one beside it.
#[derive(Default)]
pub(super) struct Terminal {
    open: Arc<Mutex<Option<Open>>>,
}

/// The step whose line is the terminal's last.
struct Open {
    id: u64,
    what: String,
    began: Instant,
    /// Whether something else is writing to the terminal: the line is left alone until it's done.
    left: bool,
    /// Dropped with it, which ends the ticking.
    _running: Sender<()>,
}

/// How often a step's line says how long it's taken.
const TICK: Duration = Duration::from_secs(1);

/// To the start of the line, and all of it cleared.
const AFRESH: &str = "\r\x1b[K";

fn put(bytes: &[u8]) {
    let mut err = std::io::stderr().lock();
    let _ = err.write_all(bytes);
    let _ = err.flush();
}

impl Open {
    /// Its line, while it runs.
    fn line(&self) -> String {
        match self.began.elapsed().as_secs() {
            0 => format!("  {}...", self.what),
            n => format!("  {}... {n}s", self.what),
        }
    }
}

fn held(open: &Mutex<Option<Open>>) -> MutexGuard<'_, Option<Open>> {
    open.lock().unwrap_or_else(|p| p.into_inner())
}

impl Watcher for Terminal {
    /// Above the line of the step it's said in, if there's one.
    fn said(&self, message: &str) {
        match held(&self.open).as_ref().filter(|s| !s.left) {
            Some(step) => put(format!("{AFRESH}{message}\n{}", step.line()).as_bytes()),
            None => put(format!("{message}\n").as_bytes()),
        }
    }

    fn began(&self, step: &Step) {
        let mut open = held(&self.open);
        if open.is_some() || !std::io::stderr().is_terminal() {
            return;
        }
        let (running, ended) = channel();
        let shown = Open {
            id: step.id,
            what: step.what.clone(),
            began: Instant::now(),
            left: false,
            _running: running,
        };
        put(shown.line().as_bytes());
        *open = Some(shown);
        drop(open);
        let (open, id) = (self.open.clone(), step.id);
        std::thread::spawn(move || {
            while ended.recv_timeout(TICK) == Err(RecvTimeoutError::Timeout) {
                if let Some(step) = held(&open).as_ref().filter(|s| s.id == id && !s.left) {
                    put(format!("{AFRESH}{}", step.line()).as_bytes());
                }
            }
        });
    }

    fn ended(&self, step: &Step) {
        let mut open = held(&self.open);
        if let Some(step) = open.take_if(|s| s.id == step.id) {
            let afresh = if step.left { "" } else { AFRESH };
            let took = step.began.elapsed().as_secs_f64();
            put(format!("{afresh}  {}... {took:.1}s\n", step.what).as_bytes());
        }
    }

    /// The terminal's left to it: the step's line says no more until it ends.
    fn output(&self, bytes: &[u8]) {
        let mut open = held(&self.open);
        if let Some(step) = open.as_mut().filter(|s| !s.left) {
            step.left = true;
            put(AFRESH.as_bytes());
        }
        put(bytes);
    }
}
