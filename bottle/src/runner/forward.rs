//! A runner's forwards: unix sockets here, reachable there, over its shared connection, kept up.
//!
//! They hold that connection open for as long as they're kept, so a key whose use is asked about is
//! asked about once, not each time something's run there.

use std::io::{BufRead, BufReader, Read};

use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use std::{io, thread};

use super::ssh::Runner;
use super::{MOST_BACKOFF, other};

/// What the command that holds a forward says once it sees its sockets there.
const UP: &str = "bottle: forwarded";

/// `runner forward NAME THERE=HERE...` (see the module's doc).
pub(super) fn forward(name: &str, forwards: &[String]) -> io::Result<()> {
    let parent = rustix::process::getppid();
    forward_until(
        name,
        forwards,
        &|| rustix::process::getppid() != parent,
        &|_| (),
    )
}

/// Forwards `forwards` (THERE=HERE) to runner `name` until `gone` says to stop: `runner forward`'s
/// loop, which bottle serve runs in a thread of its own for each runner it forwards to. `now` is told
/// each time they're there (Ok), and each time they aren't, and why. It ends, too, if the runner
/// wouldn't have the key, or its use was refused here: trying again would only ask again.
pub fn forward_until(
    name: &str,
    forwards: &[String],
    gone: &dyn Fn() -> bool,
    now: &dyn Fn(Result<(), String>),
) -> io::Result<()> {
    let runner = Runner::named(name)?;
    let pairs: Vec<(&str, &str)> = forwards
        .iter()
        .map(|f| {
            f.split_once('=')
                .ok_or_else(|| other(format!("{f}: not THERE=HERE")))
        })
        .collect::<io::Result<_>>()?;
    let mut backoff = Duration::from_secs(1);
    while !gone() {
        let since = Instant::now();
        let why = match connect(&runner, &pairs, gone, now) {
            Ok(None) => return Ok(()),
            Ok(Some(why)) => why,
            Err(e) => e.to_string(),
        };
        eprintln!("bottle: forward to {name} dropped: {why}");
        let denied = why.contains("Permission denied");
        now(Err(why));
        if denied {
            eprintln!("bottle: not forwarding to {name} until it's next asked for");
            return Ok(());
        }
        // One that held a while starts over: a drop isn't a failure to connect.
        if since.elapsed() > MOST_BACKOFF {
            backoff = Duration::from_secs(1);
        }
        let waited = Instant::now();
        while waited.elapsed() < backoff && !gone() {
            thread::sleep(Duration::from_millis(200));
        }
        backoff = (backoff * 2).min(MOST_BACKOFF);
    }
    Ok(())
}

/// `pairs` forwarded, and held, until that drops (Some, why) or whoever started this has gone (None).
pub(super) fn connect(
    runner: &Runner,
    pairs: &[(&str, &str)],
    gone: &dyn Fn() -> bool,
    now: &dyn Fn(Result<(), String>),
) -> io::Result<Option<String>> {
    let asked = |what: &str| -> io::Result<std::process::Output> {
        let mut ssh = runner.shared()?;
        ssh.args(["-O", what]);
        for (there, here) in pairs {
            ssh.args(["-R", &format!("{there}:{here}")]);
        }
        ssh.args(["--", &runner.destination])
            .stdin(Stdio::null())
            .output()
    };
    // Whatever a forward that died left, gone first. The shared connection keeps what it was asked
    // to forward, and wouldn't do it again, and ssh won't bind over a socket. If there's no such
    // connection, there's nothing to cancel, and asking doesn't make one.
    let _ = asked("cancel");
    let theres: Vec<String> = pairs.iter().map(|(t, _)| crate::shell::quote(t)).collect();
    let dirs: Vec<String> = pairs
        .iter()
        .filter_map(|(t, _)| t.rsplit_once('/').map(|(d, _)| crate::shell::quote(d)))
        .collect();
    let made = runner.run(
        &format!("mkdir -p {} && rm -f {}", dirs.join(" "), theres.join(" ")),
        None,
    )?;
    if !made.status.success() {
        return Ok(Some(
            String::from_utf8_lossy(&made.stderr).trim().to_string(),
        ));
    }
    // Asked of the connection there is: given to an ssh of its own, one that's refused is tried
    // again on another connection.
    let forwarded = asked("forward")?;
    if !forwarded.status.success() {
        let said = String::from_utf8_lossy(&forwarded.stderr);
        return Ok(Some(
            said.trim()
                .lines()
                .next()
                .unwrap_or("ssh -O forward failed")
                .into(),
        ));
    }
    let there: Vec<String> = theres.iter().map(|t| format!("test -S {t}")).collect();
    let mut ssh = runner.ssh(Some(false));
    // cat ends with its stdin, which is this process's to close: nothing's left there.
    ssh.arg(format!(
        "{} && echo '{UP}' && exec cat >/dev/null",
        there.join(" && ")
    ))
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let mut child = ssh.spawn()?;
    let said_up = Arc::new(AtomicBool::new(false));
    if let Some(stdout) = child.stdout.take() {
        let said_up = said_up.clone();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if line == UP {
                    said_up.store(true, Ordering::Relaxed);
                }
            }
        });
    }
    let mut up = false;
    loop {
        if !up && said_up.load(Ordering::Relaxed) {
            up = true;
            eprintln!("bottle: forwarding to {}", runner.name);
            now(Ok(()));
        }
        if let Some(status) = child.try_wait()? {
            let mut said = String::new();
            if let Some(mut stderr) = child.stderr.take() {
                let _ = stderr.read_to_string(&mut said);
            }
            let why = said
                .lines()
                .last()
                .map_or(format!("ssh exited: {status}"), String::from);
            return Ok(Some(why));
        }
        if gone() {
            let _ = child.kill();
            let _ = child.wait();
            let _ = asked("cancel");
            return Ok(None);
        }
        thread::sleep(Duration::from_millis(if up { 200 } else { 20 }));
    }
}
