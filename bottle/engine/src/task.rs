//! An operation as it's asked for: who's told how it's going, and whether it's to stop.
//!
//! Whoever asks for one, a command or bottle serve, makes its Task, with a Watcher of its own and a
//! flag it sets to stop it, and it goes with everything the operation does: in the Engine, in what's
//! known of bottles (bottles::Known), and in the way to each bottle-runner (machines::Cli). None of it
//! is the process's, so two operations at once have nothing of each other's.
//!
//! One that's cancelled fails at its next step, with "interrupted", and whatever undoes it on failure
//! runs, as it would for any other: what undoes is a Task of the same Watcher that can't be cancelled
//! (undoing), its programs each in a process group of its own, out of a Ctrl-C's reach.
//!
//! A program it's running isn't stopped by the flag. The terminal's Ctrl-C reaches both.

use std::os::unix::process::CommandExt;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub const INTERRUPTED: &str = "interrupted";

/// Told how an operation is going, as it goes, from any of its threads.
pub trait Watcher: Send + Sync {
    /// Something to say to whoever asked. It's in the log already.
    fn said(&self, message: &str);
    /// A step, which may take a while, has begun. One can begin within another, or beside one.
    fn began(&self, step: &Step);
    /// It's over, however it went.
    fn ended(&self, step: &Step);
    /// What a program the operation runs says as it comes, whole lines or not.
    fn output(&self, bytes: &[u8]);
}

/// A step of an operation.
pub struct Step {
    /// Its own, of all this process's.
    pub id: u64,
    /// What it does: "Starting its machine".
    pub what: String,
}

#[derive(Clone)]
pub struct Task {
    watcher: Arc<dyn Watcher>,
    cancelled: Arc<AtomicBool>,
    undoing: bool,
}

impl Task {
    /// One whose `watcher` is told how it goes, and that stops once `cancelled` is set.
    pub fn new(watcher: Arc<dyn Watcher>, cancelled: Arc<AtomicBool>) -> Task {
        Task {
            watcher,
            cancelled,
            undoing: false,
        }
    }

    /// The same, for what undoes it: it runs to the end, cancelled or not.
    pub fn undoing(&self) -> Task {
        Task {
            undoing: true,
            ..self.clone()
        }
    }

    /// Refused, if it's been cancelled (but for an undoing).
    pub fn check(&self) -> Result<(), String> {
        if !self.undoing && self.cancelled.load(Ordering::Relaxed) {
            return Err(INTERRUPTED.into());
        }
        Ok(())
    }

    /// `command`, about to start: refused if this was cancelled. In an undoing, in a process group of
    /// its own.
    pub fn guard(&self, command: &mut Command) -> Result<(), String> {
        if self.undoing {
            command.process_group(0);
        }
        self.check()
    }

    /// `message`, told, and recorded from `name`.
    pub fn say(&self, name: &str, message: &str) {
        self.watcher.said(message);
        crate::log::write(name, message);
    }

    /// `f`, a step, `what` it does: told of, and timed.
    pub fn step<T>(&self, what: &str, f: impl FnOnce() -> T) -> T {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        /// Ends it as it's dropped, however it went.
        struct Ending<'a>(&'a Task, Step);
        impl Drop for Ending<'_> {
            fn drop(&mut self) {
                self.0.watcher.ended(&self.1);
            }
        }
        crate::timing::span(what, || {
            let step = Step {
                id: NEXT.fetch_add(1, Ordering::Relaxed),
                what: what.into(),
            };
            self.watcher.began(&step);
            let _ending = Ending(self, step);
            f()
        })
    }

    /// What a program it runs just said.
    pub fn output(&self, bytes: &[u8]) {
        if !bytes.is_empty() {
            self.watcher.output(bytes);
        }
    }
}

impl std::fmt::Debug for Task {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Task")
            .field("cancelled", &self.cancelled)
            .field("undoing", &self.undoing)
            .finish_non_exhaustive()
    }
}

/// `say!(task, "bottles", "{} is ready", name)`: told and recorded, as Task::say has it.
#[doc(hidden)]
#[macro_export]
macro_rules! __say {
    ($task:expr, $name:expr, $($arg:tt)*) => {
        $task.say($name, &format!($($arg)*))
    };
}
pub use __say as say;

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::sync::Mutex;

    /// What a Watcher was told, in order.
    #[derive(Default)]
    pub struct Heard(pub Mutex<Vec<String>>);

    impl Heard {
        fn add(&self, what: String) {
            self.0.lock().unwrap().push(what);
        }
    }

    impl Watcher for Heard {
        fn said(&self, message: &str) {
            self.add(message.into());
        }
        fn began(&self, step: &Step) {
            self.add(format!("+{}", step.what));
        }
        fn ended(&self, step: &Step) {
            self.add(format!("-{}", step.what));
        }
        fn output(&self, bytes: &[u8]) {
            self.add(String::from_utf8_lossy(bytes).into_owned());
        }
    }

    /// One nobody watches, or cancels.
    pub fn unwatched() -> Task {
        Task::new(Arc::new(Heard::default()), Arc::default())
    }

    #[test]
    fn cancelled_a_step_is_refused_but_an_undoings_runs() {
        let cancelled = Arc::new(AtomicBool::new(false));
        let task = Task::new(Arc::new(Heard::default()), cancelled.clone());
        let other = unwatched();
        assert!(task.check().is_ok());
        cancelled.store(true, Ordering::Relaxed);
        assert_eq!(task.check().unwrap_err(), "interrupted");
        assert_eq!(
            task.guard(&mut Command::new("true")).unwrap_err(),
            "interrupted"
        );
        let mut command = Command::new("true");
        assert!(task.undoing().guard(&mut command).is_ok());
        assert!(command.status().unwrap().success());
        // It's still cancelled itself, and no other is.
        assert!(task.check().is_err());
        assert!(other.check().is_ok());
    }

    #[test]
    fn its_watcher_hears_each_step_end_however_it_went() {
        let heard = Arc::new(Heard::default());
        let task = Task::new(heard.clone(), Arc::default());
        let failed: Result<(), String> = task.step("Making it", || {
            task.output(b"half a l");
            task.output(b"");
            Err("no".into())
        });
        assert!(failed.is_err());
        let quiet = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            task.undoing().step("Undoing it", || panic!("no"))
        }));
        assert!(quiet.is_err());
        assert_eq!(
            *heard.0.lock().unwrap(),
            [
                "+Making it",
                "half a l",
                "-Making it",
                "+Undoing it",
                "-Undoing it"
            ]
        );
    }
}
