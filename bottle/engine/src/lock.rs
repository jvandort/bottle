//! Locks between processes: an advisory lock on a file, which the system lets go of however its
//! holder ends, crashed or killed. Whoever holds one alone writes in the file what it's doing, for
//! whoever waits. Several may share one instead, and then none says. A process that opens the file
//! again doesn't hold its lock twice: its second open waits for its first, as another process would.
//! Its holder may delete the file, and its directory: whoever was waiting for it opens it again.
//!
//! What each lock is for, and what's done once it's held, is its user's. This only takes it.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{self, Read, Seek, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::task::Task;

/// How long a wait for a lock sleeps between tries.
const TRY: Duration = Duration::from_millis(100);

/// A lock, held until this is dropped.
#[derive(Debug)]
pub struct Held {
    _file: File,
}

/// The lock on the file at a path, made if it isn't there. The directory it's in must be.
#[derive(Debug, Clone)]
pub struct Lock {
    path: PathBuf,
}

impl Lock {
    pub fn at(path: impl Into<PathBuf>) -> Lock {
        Lock { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Held alone, `doing` what's said, or None if anyone holds it.
    pub fn try_take(&self, doing: &str) -> Result<Option<Held>, String> {
        let mut file = loop {
            let file = self.open()?;
            match file.try_lock() {
                Ok(()) if self.is(&file)? => break file,
                Ok(()) => {}
                Err(TryLockError::WouldBlock) => return Ok(None),
                Err(TryLockError::Error(e)) => return Err(self.failed(e)),
            }
        };
        file.set_len(0)
            .and_then(|()| file.rewind())
            .and_then(|()| file.write_all(doing.as_bytes()))
            .map_err(|e| self.failed(e))?;
        Ok(Some(Held { _file: file }))
    }

    /// Held alone, `doing` what's said, waited for. `waiting` is told what the holder is doing, once,
    /// if it's to be waited for, and the wait ends when `task` is cancelled.
    pub fn take(
        &self,
        task: &Task,
        doing: &str,
        waiting: impl FnOnce(&str),
    ) -> Result<Held, String> {
        let mut waiting = Some(waiting);
        loop {
            if let Some(held) = self.try_take(doing)? {
                return Ok(held);
            }
            if let Some(waiting) = waiting.take() {
                waiting(&self.holder());
            }
            std::thread::sleep(TRY);
            task.check()?;
        }
    }

    /// Held alone, `doing` what's said, waited for as long as it takes, where nothing can cancel
    /// the wait.
    pub fn wait(&self, doing: &str) -> Result<Held, String> {
        let mut file = loop {
            let file = self.open()?;
            file.lock().map_err(|e| self.failed(e))?;
            if self.is(&file)? {
                break file;
            }
        };
        file.set_len(0)
            .and_then(|()| file.rewind())
            .and_then(|()| file.write_all(doing.as_bytes()))
            .map_err(|e| self.failed(e))?;
        Ok(Held { _file: file })
    }

    /// Held along with whoever else shares it, waited for while anyone holds it alone. `waiting` is
    /// told what that one's doing, once, if it's to be waited for, and the wait ends when `task` is
    /// cancelled.
    pub fn share(&self, task: &Task, waiting: impl FnOnce(&str)) -> Result<Held, String> {
        let mut waiting = Some(waiting);
        loop {
            let file = self.open()?;
            match file.try_lock_shared() {
                Ok(()) if self.is(&file)? => return Ok(Held { _file: file }),
                Ok(()) => continue,
                Err(TryLockError::WouldBlock) => {}
                Err(TryLockError::Error(e)) => return Err(self.failed(e)),
            }
            if let Some(waiting) = waiting.take() {
                waiting(&self.holder());
            }
            std::thread::sleep(TRY);
            task.check()?;
        }
    }

    /// What whoever holds it alone said it's doing, or last did: "" if nobody said.
    pub fn holder(&self) -> String {
        let mut doing = String::new();
        let _ = File::open(&self.path).and_then(|mut f| f.read_to_string(&mut doing));
        doing
    }

    fn open(&self) -> Result<File, String> {
        OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&self.path)
            .map_err(|e| self.failed(e))
    }

    /// Whether `file`, locked, is still the one at the path: its holder may have deleted it, or
    /// it and its directory, and then it's no one's lock, and the one at the path, if any, is.
    fn is(&self, file: &File) -> Result<bool, String> {
        let held = file.metadata().map_err(|e| self.failed(e))?;
        Ok(match std::fs::metadata(&self.path) {
            Ok(now) => (now.dev(), now.ino()) == (held.dev(), held.ino()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => false,
            Err(e) => return Err(self.failed(e)),
        })
    }

    fn failed(&self, e: io::Error) -> String {
        format!("{}: {e}", self.path.display())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task::tests::{Heard, unwatched};
    use crate::tempdir;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn one_holds_it_alone_and_says_what_its_doing() {
        let dir = tempdir::Dir::new();
        let lock = Lock::at(dir.path().join("lock"));
        let held = lock.try_take("paused").unwrap().unwrap();
        assert!(lock.try_take("stopped").unwrap().is_none());
        assert_eq!(lock.holder(), "paused");
        drop(held);
        assert!(lock.try_take("stopped").unwrap().is_some());
        assert_eq!(lock.holder(), "stopped");
    }

    #[test]
    fn many_share_it_and_none_holds_it_alone_meanwhile() {
        let dir = tempdir::Dir::new();
        let lock = Lock::at(dir.path().join("lock"));
        let task = unwatched();
        let one = lock.share(&task, |_| panic!("waited")).unwrap();
        let two = lock.share(&task, |_| panic!("waited")).unwrap();
        assert!(lock.try_take("swept").unwrap().is_none());
        drop((one, two));
        assert!(lock.try_take("swept").unwrap().is_some());
    }

    #[test]
    fn a_wait_says_what_for_once_and_ends_as_its_holder_lets_go() {
        let dir = tempdir::Dir::new();
        let lock = Lock::at(dir.path().join("lock"));
        let held = lock.try_take("archived").unwrap().unwrap();
        let other = lock.clone();
        let waiter = std::thread::spawn(move || {
            let mut told = Vec::new();
            let held = other.take(&unwatched(), "started", |doing| {
                told.push(doing.to_string())
            });
            (held.is_ok(), told)
        });
        std::thread::sleep(Duration::from_millis(300));
        drop(held);
        assert_eq!(waiter.join().unwrap(), (true, vec!["archived".to_string()]));
        assert_eq!(lock.holder(), "started");
    }

    #[test]
    fn a_waiter_whose_file_its_holder_deleted_takes_the_one_there_now() {
        let dir = tempdir::Dir::new();
        let lock = Lock::at(dir.path().join("lock"));
        let held = lock.try_take("deleted").unwrap().unwrap();
        let other = lock.clone();
        let waiter = std::thread::spawn(move || other.wait("made").unwrap());
        std::thread::sleep(Duration::from_millis(300));
        std::fs::remove_file(lock.path()).unwrap();
        let taken = lock.try_take("made again").unwrap().unwrap();
        drop(held);
        std::thread::sleep(Duration::from_millis(300));
        // It waits for the one at the path now, not the one deleted.
        assert!(!waiter.is_finished());
        assert_eq!(lock.holder(), "made again");
        drop(taken);
        drop(waiter.join().unwrap());
        assert_eq!(lock.holder(), "made");
    }

    #[test]
    fn a_wait_ends_when_its_task_is_cancelled() {
        let dir = tempdir::Dir::new();
        let lock = Lock::at(dir.path().join("lock"));
        let _held = lock.try_take("deleted").unwrap().unwrap();
        let cancelled = Arc::new(AtomicBool::new(false));
        let task = Task::new(Arc::new(Heard::default()), cancelled.clone());
        let flag = cancelled.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            flag.store(true, Ordering::Relaxed);
        });
        assert!(lock.take(&task, "started", |_| {}).is_err());
        assert!(lock.share(&task, |_| {}).is_err());
    }
}
