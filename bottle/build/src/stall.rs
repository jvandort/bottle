//! A build's step that's gone quiet: what its machine is doing, said for whoever's waiting, and for
//! the build's log. A step can be quiet and well (a long compile), so nothing's stopped for it.

use std::io;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::thread;
use std::time::{Duration, Instant};

/// How long a step says nothing before it's looked at, then twice as long each time.
pub const QUIET: Duration = Duration::from_secs(30);

/// How long the machine gets to answer.
pub const ANSWER: Duration = Duration::from_secs(10);

/// What's running in the VM, from /proc alone, as an image needn't have `ps`: each process's pid,
/// state, where in the kernel it waits, and command line, zombies by name. Then the agent's own
/// threads, as it's the one to see a step end.
pub const LOOK: &str = r#"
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

/// When a step was last heard from.
pub struct Watch(Mutex<Instant>);

impl Default for Watch {
    fn default() -> Watch {
        Watch(Mutex::new(Instant::now()))
    }
}

impl Watch {
    pub fn heard(&self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
    }

    fn at(&self) -> Instant {
        *self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Calls `quiet_for`, with how long it's been, whenever nothing's been heard for `quiet`, then
    /// for twice as long, and so on, until it `ended`, which whoever says so unparks this thread for.
    pub fn until(&self, ended: &AtomicBool, quiet: Duration, quiet_for: impl Fn(Duration)) {
        let (mut since, mut wait) = (self.at(), quiet);
        while !ended.load(Ordering::Relaxed) {
            // Looked at again at least every `quiet`: heard from meanwhile, it starts over.
            let left = (since + wait).saturating_duration_since(Instant::now());
            thread::park_timeout(left.min(quiet));
            let last = self.at();
            if last != since {
                (since, wait) = (last, quiet);
            } else if since.elapsed() >= wait && !ended.load(Ordering::Relaxed) {
                quiet_for(since.elapsed());
                wait *= 2;
            }
        }
    }
}

/// What `ask`, which runs LOOK in the machine, says, a line each, or that it doesn't `within`: it's
/// then left to end when it does. Its exit status and output are what it returns.
pub fn look(
    within: Duration,
    ask: impl FnOnce() -> io::Result<(i32, Vec<u8>)> + Send + 'static,
) -> io::Result<Vec<String>> {
    let (tell, told) = channel();
    thread::spawn(move || {
        let _ = tell.send(ask());
    });
    match told.recv_timeout(within) {
        Ok(Ok((0, said))) => Ok(String::from_utf8_lossy(&said)
            .lines()
            .map(String::from)
            .collect()),
        Ok(Ok((status, _))) => Err(io::Error::other(format!(
            "asking it failed (exit {status})"
        ))),
        Ok(Err(e)) => Err(e),
        Err(_) => Err(io::Error::other(format!(
            "no answer in {} seconds: it, or the way to it, is stuck",
            within.as_secs()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quiet_step_is_told_of_less_and_less_until_its_heard_from_or_ends() {
        let quiet = Duration::from_millis(100);
        let (tell, told) = channel();
        let (watch, ended) = (Watch::default(), AtomicBool::new(false));
        thread::scope(|scope| {
            let (watch, ended) = (&watch, &ended);
            let watching = scope.spawn(move || {
                watch.until(ended, quiet, |d| {
                    let _ = tell.send((Instant::now(), d));
                });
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
            watch.heard();
            let (at, again) = std::iter::from_fn(|| Some(next()))
                .find(|(at, d)| *at - *d >= heard)
                .unwrap();
            assert!(again >= quiet && at > heard, "{again:?}");
            ended.store(true, Ordering::Relaxed);
            watching.thread().unpark();
            let since = Instant::now();
            watching.join().unwrap();
            assert!(since.elapsed() < Duration::from_secs(5));
        });
    }

    #[test]
    fn a_machine_that_doesnt_answer_is_given_up_on() {
        let said = look(Duration::from_millis(100), || {
            thread::sleep(Duration::from_secs(5));
            Ok((0, vec![]))
        });
        let said = said.unwrap_err();
        assert!(said.to_string().contains("no answer"), "{said}");
        assert!(look(ANSWER, || Ok((1, vec![]))).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn whats_running_is_read_from_proc() {
        use std::process::Command;
        let mut child = Command::new("sleep").arg("61.5").spawn().unwrap();
        let said = look(ANSWER, || {
            let out = Command::new("sh").args(["-c", LOOK]).output()?;
            Ok((out.status.code().unwrap(), out.stdout))
        });
        let said = said.unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        let its = format!("{} ", child.id());
        let line = said.iter().find(|l| l.starts_with(&its));
        assert!(line.is_some_and(|l| l.ends_with("sleep 61.5 ")), "{said:?}");
        assert!(
            said.iter().any(|l| l.starts_with("agent thread ")),
            "{said:?}"
        );
    }
}
