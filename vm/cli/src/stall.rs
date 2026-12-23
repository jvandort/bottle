//! A build's step that's gone quiet: what the VM is doing, said for whoever's waiting, and for the
//! build's log. A step can be quiet and well (a long compile), so nothing's stopped for it.

use std::io::{self, Write};
use std::path::Path;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use bottle_agent_client::{Error, Start, run};

/// How long a step says nothing before it's looked at, then twice as long each time.
pub const QUIET: Duration = Duration::from_secs(30);

/// How long the VM gets to answer.
const ANSWER: Duration = Duration::from_secs(10);

/// What's running in the VM, from /proc alone, as an image needn't have `ps`: each process's pid,
/// state, where in the kernel it waits, and command line, zombies by name. Then the agent's own
/// threads, as it's the one to see a step end.
const LOOK: &str = r#"
for p in /proc/[0-9]*; do
  pid=${p#/proc/}
  [ "$pid" = $$ ] && continue
  state=$(sed -n 's/^State:[[:space:]]*//p' "$p/status" 2>/dev/null) || continue
  line=$(tr '\0\n' '  ' < "$p/cmdline" 2>/dev/null | cut -c1-160)
  case "$state" in Z*) line="[$(cat "$p/comm" 2>/dev/null)]";; esac
  [ -n "$line" ] && echo "$pid $state $(cat "$p/wchan" 2>/dev/null) $line"
done
for t in /proc/1/task/*; do
  echo "agent thread $(cat "$t/comm" 2>/dev/null) $(cat "$t/wchan" 2>/dev/null)"
done
true"#;

/// Watches a step until dropped.
pub struct Watch {
    heard: Arc<Mutex<Instant>>,
    _ends: Sender<()>,
}

impl Watch {
    /// Calls `quiet_for`, with how long it's been, whenever nothing's been written to `stderr()`
    /// for `quiet`, then for twice as long, and so on.
    pub fn start(quiet: Duration, quiet_for: impl Fn(Duration) + Send + 'static) -> Watch {
        let heard = Arc::new(Mutex::new(Instant::now()));
        let (ends, ended) = channel();
        let last = Arc::clone(&heard);
        // Not waited for: a VM that doesn't answer would hold up a step that's ended.
        thread::spawn(move || watch(quiet, &last, &ended, quiet_for));
        Watch { heard, _ends: ends }
    }

    /// This process's stderr, each write heard.
    pub fn stderr(&self) -> Heard {
        Heard(Arc::clone(&self.heard))
    }
}

fn at(heard: &Mutex<Instant>) -> Instant {
    *heard.lock().unwrap_or_else(|e| e.into_inner())
}

fn watch(
    quiet: Duration,
    heard: &Mutex<Instant>,
    ended: &Receiver<()>,
    quiet_for: impl Fn(Duration),
) {
    let (mut since, mut wait) = (at(heard), quiet);
    loop {
        // Looked at again at least every `quiet`: heard from meanwhile, it starts over.
        let left = (since + wait).saturating_duration_since(Instant::now());
        if ended.recv_timeout(left.min(quiet)) != Err(RecvTimeoutError::Timeout) {
            return;
        }
        let last = at(heard);
        if last != since {
            (since, wait) = (last, quiet);
        } else if since.elapsed() >= wait {
            quiet_for(since.elapsed());
            wait *= 2;
        }
    }
}

pub struct Heard(Arc<Mutex<Instant>>);

impl Write for Heard {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
        io::stderr().write(data)
    }

    fn flush(&mut self) -> io::Result<()> {
        io::stderr().flush()
    }
}

/// What the VM whose agent is at `socket` is doing, or that it doesn't say, a line each.
pub fn look(socket: &Path) -> Vec<String> {
    let (tell, told) = channel();
    let socket = socket.to_path_buf();
    thread::spawn(move || {
        let start = Start {
            argv: vec!["sh".into(), "-c".into(), LOOK.into()],
            cwd: Some("/".into()),
            ..Start::default()
        };
        let mut said = Vec::new();
        let ran: Result<_, Error> = run(
            &socket,
            start,
            io::empty(),
            &mut said,
            &mut io::sink(),
            channel().1,
        );
        let _ = tell.send(match ran {
            Ok(_) => String::from_utf8_lossy(&said)
                .lines()
                .map(String::from)
                .collect(),
            Err(e) => vec![format!("the VM can't say what's running: {e}")],
        });
    });
    told.recv_timeout(ANSWER).unwrap_or_else(|_| {
        vec![format!(
            "the VM hasn't said what's running in {} seconds: it, or the way to it, is stuck",
            ANSWER.as_secs()
        )]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quiet_step_is_told_of_less_and_less_until_its_heard_from_or_ends() {
        let quiet = Duration::from_millis(100);
        let (tell, told) = channel();
        let watch = Watch::start(quiet, move |d| {
            let _ = tell.send((Instant::now(), d));
        });
        let next = || told.recv_timeout(Duration::from_secs(10)).unwrap();
        let (_, first) = next();
        let (_, second) = next();
        assert!(
            first >= quiet && second >= quiet * 2,
            "{first:?} {second:?}"
        );
        // From the start again: told of how long it's been since.
        let heard = Instant::now();
        watch.stderr().write_all(b"\n").unwrap();
        let (at, again) = std::iter::from_fn(|| Some(next()))
            .find(|(at, d)| *at - *d >= heard)
            .unwrap();
        assert!(again >= quiet && at > heard, "{again:?}");
        // Ended, it says no more: what tells is dropped.
        drop(watch);
        let ended = Instant::now();
        while told.recv_timeout(Duration::from_secs(10)).is_ok() {}
        assert!(ended.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_vm_that_isnt_there_is_said_not_to_answer() {
        let said = look(Path::new("/nonexistent/agent.sock"));
        assert!(said[0].contains("can't say what's running"), "{said:?}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn whats_running_is_read_from_proc() {
        let mut child = std::process::Command::new("sleep")
            .arg("61.5")
            .spawn()
            .unwrap();
        let out = std::process::Command::new("sh")
            .args(["-c", LOOK])
            .output()
            .unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        let out = String::from_utf8_lossy(&out.stdout).into_owned();
        let its = format!("{} ", child.id());
        let line = out.lines().find(|l| l.starts_with(&its));
        assert!(line.is_some_and(|l| l.ends_with("sleep 61.5 ")), "{out}");
        assert!(out.contains("\nagent thread "), "{out}");
    }
}
