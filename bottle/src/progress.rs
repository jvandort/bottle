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
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// The step whose line is the terminal's last.
struct Open {
    what: String,
    began: Instant,
    /// Whether something else is writing to the terminal: the line is left alone until it's done.
    left: bool,
}

static OPEN: Mutex<Option<Open>> = Mutex::new(None);

/// How often a step's line says how long it's taken.
const TICK: Duration = Duration::from_secs(1);

/// To the start of the line, and all of it cleared.
const AFRESH: &str = "\r\x1b[K";

fn open() -> MutexGuard<'static, Option<Open>> {
    OPEN.lock().unwrap_or_else(|p| p.into_inner())
}

fn put(text: &str) {
    let mut err = std::io::stderr().lock();
    let _ = err.write_all(text.as_bytes());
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

/// Ends the step's line as it's dropped, however the step ended.
struct Ending;

impl Drop for Ending {
    fn drop(&mut self) {
        if let Some(step) = open().take() {
            let afresh = if step.left { "" } else { AFRESH };
            let took = step.began.elapsed().as_secs_f64();
            put(&format!("{afresh}  {}... {took:.1}s\n", step.what));
        }
    }
}

/// `f`, a step of the command, `what` it does ("Starting its machine"): timed, and shown while it
/// runs. One within another is only timed.
pub fn step<T>(what: &str, f: impl FnOnce() -> T) -> T {
    crate::timing::span(what, || {
        {
            let mut open = open();
            if open.is_some() || !std::io::stderr().is_terminal() {
                drop(open);
                return f();
            }
            let step = Open {
                what: what.into(),
                began: Instant::now(),
                left: false,
            };
            put(&step.line());
            *open = Some(step);
        }
        let _ending = Ending;
        std::thread::scope(|scope| {
            // Dropped as f ends, even by a panic, which ends the ticking.
            let (_running, ended) = channel::<()>();
            scope.spawn(move || {
                while ended.recv_timeout(TICK) == Err(RecvTimeoutError::Timeout) {
                    if let Some(step) = open().as_ref().filter(|s| !s.left) {
                        put(&format!("{AFRESH}{}", step.line()));
                    }
                }
            });
            f()
        })
    })
}

/// `message`, on stderr: above the line of the step it's said in, if there's one.
pub fn say(message: &str) {
    match open().as_ref().filter(|s| !s.left) {
        Some(step) => put(&format!("{AFRESH}{message}\n{}", step.line())),
        None => eprintln!("{message}"),
    }
}

/// The terminal left to a program about to write on it: the step's line says no more until it ends.
pub fn leave() {
    if let Some(step) = open().as_mut().filter(|s| !s.left) {
        step.left = true;
        put(AFRESH);
    }
}
