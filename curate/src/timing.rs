//! How long each command took, and where the time went.
//!
//! Every command appends one entry to `.git/curate/log`. It says when the command ran, what it
//! was, how long it took, and how much of that was git. A command slower than CURATE_SLOW seconds
//! (default 1) also lists every subprocess it ran, in order, with when each started and how long
//! it took. Time spent waiting for you to answer a question is listed too, but apart, since it
//! isn't curate being slow. So when one feels slow, the log already says why. Some things are
//! worth knowing however long the command took, such as a fast path git refused and why. Those
//! are noted under it always (`note`).
//!
//! Always on, because the slow ones are the ones you didn't expect. Nothing is written until a
//! review has created `.git/curate`, and logging never creates it. Whether that directory exists
//! is what tells curate there is anything here at all.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use time::{OffsetDateTime, UtcOffset};

/// Past this, the log becomes log.1 and starts over.
const LOG_LIMIT: u64 = 1 << 20;

/// What the log lists under a slow command.
enum Call {
    /// A process curate ran, with its arguments.
    Ran(Vec<String>),
    /// A question the person took this long to answer.
    Waiting,
    /// A name asked of the cat-file process, which was counted when it started.
    Lookup(String),
    /// Something to say whatever the time.
    Note(String),
}

struct Log {
    began: Instant,
    when: OffsetDateTime,
    /// (start, duration, what), the times in seconds since `began`.
    calls: Vec<(f64, f64, Call)>,
    state: Option<PathBuf>,
}

fn log() -> &'static Mutex<Log> {
    static LOG: OnceLock<Mutex<Log>> = OnceLock::new();
    LOG.get_or_init(|| {
        // The local offset can only be read while there's one thread, which there is, since
        // main starts here first.
        let now = OffsetDateTime::now_utc();
        let when = UtcOffset::current_local_offset().map_or(now, |offset| now.to_offset(offset));
        Mutex::new(Log {
            began: Instant::now(),
            when,
            calls: Vec::new(),
            state: None,
        })
    })
}

fn with<T>(f: impl FnOnce(&mut Log) -> T) -> T {
    f(&mut log()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()))
}

/// When the command began, for what follows to be timed from. Called first thing in main.
pub fn start() {
    log();
}

/// Where the log goes: this repository's .git/curate, once there is one.
pub fn log_into(state: PathBuf) {
    with(|log| log.state = Some(state));
}

/// Something this command should say in the log, slow or not. It's listed where it happened,
/// among the subprocesses, and on its own otherwise.
pub fn note(text: &str) {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    with(|log| {
        let at = log.began.elapsed().as_secs_f64();
        log.calls.push((at, 0.0, Call::Note(text)));
    });
}

fn time<T>(call: Call, f: impl FnOnce() -> T) -> T {
    let began = with(|log| log.began);
    let start = Instant::now();
    let result = f();
    let took = start.elapsed().as_secs_f64();
    let at = start.duration_since(began).as_secs_f64();
    with(|log| log.calls.push((at, took, call)));
    result
}

/// Time one subprocess, for the log.
pub fn timed<T>(argv: Vec<String>, f: impl FnOnce() -> T) -> T {
    time(Call::Ran(argv), f)
}

/// Time a question put to the cat-file process. It's listed, but isn't a subprocess.
pub fn looked_up<T>(name: String, f: impl FnOnce() -> T) -> T {
    time(Call::Lookup(name), f)
}

/// Time a question, which is the person and not curate. It's listed like a subprocess, kept out
/// of the subprocess total, and doesn't count towards whether the command was slow.
pub fn waiting<T>(f: impl FnOnce() -> T) -> T {
    time(Call::Waiting, f)
}

fn slow() -> f64 {
    std::env::var("CURATE_SLOW")
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(1.0)
}

/// An argument as a shell would need it quoted, as Python's shlex.quote does.
pub fn quote(arg: &str) -> String {
    let safe = |c: char| c.is_ascii_alphanumeric() || "@%+=:,./_-".contains(c);
    if arg.is_empty() {
        "''".into()
    } else if arg.chars().all(safe) {
        arg.into()
    } else {
        format!("'{}'", arg.replace('\'', "'\"'\"'"))
    }
}

fn quoted(argv: &[String]) -> String {
    argv.iter().map(|a| quote(a)).collect::<Vec<_>>().join(" ")
}

/// An ISO 8601 time with milliseconds and the offset, as Python's isoformat gives it.
fn iso(when: OffsetDateTime) -> String {
    let offset = when.offset();
    let (hours, minutes, _) = offset.as_hms();
    let sign = if offset.is_negative() { '-' } else { '+' };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}{sign}{:02}:{:02}",
        when.year(),
        u8::from(when.month()),
        when.day(),
        when.hour(),
        when.minute(),
        when.second(),
        when.millisecond(),
        hours.unsigned_abs(),
        minutes.unsigned_abs(),
    )
}

fn entry(log: &Log, argv: &[String], code: &str) -> String {
    let total = log.began.elapsed().as_secs_f64();
    let waited: f64 = log
        .calls
        .iter()
        .filter(|c| matches!(c.2, Call::Waiting))
        .map(|c| c.1)
        .sum();
    let lookups: Vec<f64> = log
        .calls
        .iter()
        .filter(|c| matches!(c.2, Call::Lookup(_)))
        .map(|c| c.1)
        .collect();
    let ran: Vec<f64> = log
        .calls
        .iter()
        .filter(|c| matches!(c.2, Call::Ran(_)))
        .map(|c| c.1)
        .collect();
    let asked = if waited != 0.0 {
        format!("waited for you {waited:.3}s; ")
    } else {
        String::new()
    };
    let looked = if lookups.is_empty() {
        String::new()
    } else {
        format!(
            "; lookups {:.3}s in {}",
            lookups.iter().sum::<f64>(),
            lookups.len()
        )
    };
    let mut text = format!(
        "{} pid {} {total:.3}s ({asked}subprocesses {:.3}s in {}{looked}) exit {code}: curate {}\n",
        iso(log.when),
        std::process::id(),
        ran.iter().sum::<f64>(),
        ran.len(),
        quoted(argv),
    );
    let listed = total - waited >= slow();
    for (start, took, call) in &log.calls {
        let line = match call {
            Call::Note(note) => format!("    +{start:.3}s note: {note}"),
            _ if !listed => continue,
            Call::Ran(argv) => format!("    +{start:.3}s {took:.3}s {}", quoted(argv)),
            Call::Waiting => format!("    +{start:.3}s {took:.3}s (waiting for you)"),
            Call::Lookup(name) => format!("    +{start:.3}s {took:.3}s (lookup) {name}"),
        };
        text.push_str(&line);
        text.push('\n');
    }
    text
}

/// Append this command's entry. Never fails the command it describes.
pub fn flush(argv: &[String], code: &str) {
    with(|log| {
        let Some(state) = log.state.as_ref().filter(|state| state.is_dir()) else {
            return;
        };
        let path = state.join("log");
        if fs::metadata(&path).is_ok_and(|m| m.len() > LOG_LIMIT) {
            let _ = fs::rename(&path, state.join("log.1"));
        }
        // One write on an O_APPEND file, so hooks running alongside can't interleave inside an
        // entry.
        let text = entry(log, argv, code);
        if let Ok(mut file) = OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o644)
            .open(&path)
        {
            let _ = file.write_all(text.as_bytes());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::quote;

    #[test]
    fn quotes_as_python_does() {
        assert_eq!(quote(""), "''");
        assert_eq!(quote("--from"), "--from");
        assert_eq!(quote("a b"), "'a b'");
        assert_eq!(quote("it's"), "'it'\"'\"'s'");
        assert_eq!(
            quote("refs/heads/x@{upstream}"),
            "'refs/heads/x@{upstream}'"
        );
    }
}
