//! The ssh service: ssh to the bottles a bottle may reach: a flow to port 22 of an address it was granted is joined
//! to `sshd -i` in the bottle granted there, run by bottle-runner's exec as root, wherever that bottle
//! runs (here, or on a runner, over ssh), until sshd is done. Only ever that: an address
//! granted to nothing, or to a bottle gone or made again since, reaches nothing.

use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::process::{Command, ExitCode, Stdio};

use super::service::{Bound, Caller, Flow, Service};
use super::{Bottle, exec_command, relay};
use crate::log::log;

const SSHD: &str = "mkdir -p /run/sshd && exec /usr/sbin/sshd -i -e";

/// The command a connection is relayed by.
pub const RELAY: &str = "ssh-relay";

const SSH_PORT: u16 = 22;

/// The ssh service.
pub struct Ssh;

impl Service for Ssh {
    fn serve(&self, caller: &Caller, stream: UnixStream) -> Flow {
        let header = caller.header;
        let ip = match header.address {
            IpAddr::V4(v4) => v4,
            IpAddr::V6(v6) => v6.to_ipv4_mapped().unwrap_or(Ipv4Addr::UNSPECIFIED),
        };
        // Never anywhere on the network: only ever to sshd in the bottle granted there.
        if ip.octets()[..3] != [192, 0, 2] || header.port != SSH_PORT {
            return Flow::new("-", "denied");
        }
        let (outcome, up, down) = join(caller.bound, caller.bottle, &ip.to_string(), stream);
        Flow {
            up,
            down,
            ..Flow::new("ssh", outcome)
        }
    }
}

/// Joins `stream` to sshd in the bottle `bottle` was granted at `address`: how it ended, and the
/// bytes each way.
fn join(
    bound: &dyn Bound,
    bottle: &Bottle,
    address: &str,
    stream: UnixStream,
) -> (String, u64, u64) {
    let Some(grant) = bottle.ssh.iter().find(|g| g.address == address) else {
        log!(
            "bottle.daemon",
            "{}: no ssh at {address}: {} may ssh to nothing there",
            bottle.name,
            bottle.name
        );
        return ("no-ssh".into(), 0, 0);
    };
    let there = bound.bound(&grant.bottle).filter(|b| b.id == grant.id);
    let Some(there) = there else {
        log!(
            "bottle.daemon",
            "{}: no ssh at {address}: bottle {}, which it may ssh to as {}, isn't running",
            bottle.name,
            grant.bottle,
            grant.name
        );
        return ("no-ssh".into(), 0, 0);
    };
    let command = match exec_command(&there, &["sh", "-c", SSHD], "root") {
        Ok(command) => crate::machines::argv(&command),
        Err(e) => {
            log!("bottle.daemon", "{}: sshd at {address}: {e}", bottle.name);
            return ("error".into(), 0, 0);
        }
    };
    // In a process of its own, given the connection, which outlives this one: a bottle serve
    // restarted for a rebuilt bottle takes no one's ssh with it.
    let relayed = Command::new(std::env::current_exe().unwrap_or_else(|_| "bottle".into()))
        .arg(RELAY)
        .arg(format!("{}: sshd at {address}", bottle.name))
        .args(&command)
        .stdin(OwnedFd::from(stream))
        .stderr(Stdio::inherit())
        .output();
    let said = match relayed {
        Ok(relayed) => String::from_utf8_lossy(&relayed.stdout).into_owned(),
        Err(e) => {
            log!("bottle.daemon", "{}: sshd at {address}: {e}", bottle.name);
            return ("error".into(), 0, 0);
        }
    };
    let mut bytes = said.split_whitespace().map(|n| n.parse().unwrap_or(0));
    match (bytes.next(), bytes.next()) {
        (Some(up), Some(down)) => ("ok".into(), up, down),
        _ => ("error".into(), 0, 0),
    }
}

/// `bottle ssh-relay WHAT COMMAND...`: the connection on stdin joined to COMMAND, sshd in a bottle,
/// until it's done, then the bytes each way said on stdout, if bottle serve is there to hear.
pub fn relay_main(mut args: impl Iterator<Item = String>) -> ExitCode {
    let (Some(what), Some(program)) = (args.next(), args.next()) else {
        return crate::usage_error("ssh-relay WHAT COMMAND...");
    };
    let failed = |e: std::io::Error| {
        log!("bottle.daemon", "{what}: {e}");
        ExitCode::from(crate::FAILED)
    };
    let stream = match std::io::stdin().as_fd().try_clone_to_owned() {
        Ok(fd) => UnixStream::from(fd),
        Err(e) => return failed(e),
    };
    let mut child = match Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(e) => return failed(e),
    };
    let (stdin, stdout) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
    let mut stderr = child.stderr.take().unwrap();
    let said = std::thread::spawn(move || {
        let mut said = String::new();
        let _ = stderr.read_to_string(&mut said);
        said
    });
    let (up, down) = match stream.try_clone() {
        Ok(back) => relay(stream, stdin, stdout, back),
        Err(_) => (0, 0),
    };
    let _ = child.kill();
    let status = child.wait().ok();
    let said = said.join().unwrap_or_default();
    let last = said.trim().lines().last().unwrap_or_default();
    if status.is_some_and(|s| !s.success()) && !last.is_empty() && !ended_well(last) {
        log!("bottle.daemon", "{what}: {last}");
    }
    let _ = writeln!(std::io::stdout(), "{up} {down}");
    ExitCode::SUCCESS
}

/// Whether `last`, the last thing said by sshd (or what reached it), is how sshd ends a session the
/// client closed. sshd exits 255 even then, so its status can't say.
fn ended_well(last: &str) -> bool {
    last.starts_with("Disconnected from user ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_the_client_closed_ended_well_and_a_refusal_didnt() {
        assert!(ended_well(
            "Disconnected from user genie UNKNOWN port 65535"
        ));
        assert!(!ended_well(
            "Disconnected from authenticating user genie UNKNOWN port 65535 [preauth]"
        ));
        assert!(!ended_well(
            "bottle: error: runner desktop is unreachable (Connection refused)"
        ));
        assert!(!ended_well("For more information, try '--help'."));
    }
}
