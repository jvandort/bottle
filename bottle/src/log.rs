//! bottle's logs, in its home's logs/: a line per record, stamped with the local time to the
//! millisecond, the process, and the part of bottle that says it.
//!
//! bottle serve writes its records on stderr, which whoever starts it points at serve.log. A command
//! writes its own in bottle.log (to_file): what it was asked, what it made, started, stopped, rolled
//! back and deleted, what it warned of (said on stderr too: warn), and how it ended, and how long it
//! took. Only their owner can read the logs, or list the home they're in: they name the hosts the
//! bottles reached, and the home their repos.

use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

/// The file a command writes its records in; none: stderr.
static FILE: OnceLock<Mutex<File>> = OnceLock::new();

/// A log in bottle's home, `name`.log.
pub fn path(name: &str) -> PathBuf {
    crate::home().join("logs").join(format!("{name}.log"))
}

/// The log `name`, opened for appending, private (bottle's home and its logs/ too).
pub fn open(name: &str) -> std::io::Result<File> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    for dir in [crate::home(), crate::home().join("logs")] {
        std::fs::create_dir_all(&dir)?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    }
    let file = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path(name))?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    Ok(file)
}

/// How many builds' logs are kept.
const BUILDS: usize = 20;

/// A log of its own for a build that's starting, in logs/builds, named by when: what it says goes
/// there as it's said, so it's there however the build ends. The oldest go.
pub fn build() -> std::io::Result<(File, PathBuf)> {
    use std::os::unix::fs::OpenOptionsExt;
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    // Makes logs/, private.
    open("bottle")?;
    let dir = crate::home().join("logs").join("builds");
    std::fs::create_dir_all(&dir)?;
    let mut old: Vec<PathBuf> = std::fs::read_dir(&dir)?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "log"))
        .collect();
    old.sort();
    for path in old.iter().rev().skip(BUILDS - 1) {
        let _ = std::fs::remove_file(path);
    }
    let path = dir.join(format!(
        "{}-{}-{}.log",
        now().replace(' ', "T").replace(':', "."),
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let file = std::fs::OpenOptions::new()
        .append(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    Ok((file, path))
}

/// This command's records, from now on, in the log `name`. Never fails a command: a log it can't
/// open, it goes without.
pub fn to_file(name: &str) {
    if let Ok(file) = open(name) {
        let _ = FILE.set(Mutex::new(file));
    }
}

/// `message`, said on stderr as it is, and recorded from `name`.
pub fn warn(name: &str, message: &str) {
    crate::progress::say(message);
    write(name, message);
}

/// "2026-11-14 09:15:02.123Z": now, UTC.
fn now() -> String {
    let since = std::time::UNIX_EPOCH.elapsed().unwrap_or_default();
    let t = time::OffsetDateTime::UNIX_EPOCH + since;
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}Z",
        t.year(),
        u8::from(t.month()),
        t.day(),
        t.hour(),
        t.minute(),
        t.second(),
        t.millisecond()
    )
}

/// Writes one record, from `name`, whole: lines from several threads never interleave.
pub fn write(name: &str, message: &str) {
    let line = format!("{} {} {name} {message}\n", now(), std::process::id());
    match FILE.get() {
        Some(file) => {
            let _ = file
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .write_all(line.as_bytes());
        }
        None => {
            let _ = std::io::stderr().lock().write_all(line.as_bytes());
        }
    }
}

/// `log!("bottle.daemon", "bound {}", bottle)`: a record, as write has it.
macro_rules! log {
    ($name:expr, $($arg:tt)*) => {
        $crate::log::write($name, &format!($($arg)*))
    };
}
pub(crate) use log;

/// `say!("bottles", "{} is ready", name)`: said on stderr, and recorded, as warn has it.
macro_rules! say {
    ($name:expr, $($arg:tt)*) => {
        $crate::log::warn($name, &format!($($arg)*))
    };
}
pub(crate) use say;
