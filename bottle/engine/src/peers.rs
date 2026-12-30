//! What a running bottle may have of the others: a message sent to one (send), ssh to one (sshd), and
//! the list of them (others). bottle serve carries what a bottle asks here, and says which bottles
//! there are (Bound).
//!
//! A message is sent to a bottle's name, for one with the message-any permission, or to an address
//! (addresses.rs), for whoever it was issued to. It's delivered by `bottle-event send` in the
//! recipient (the claude feature's channel), which queues it and waits until its session takes it, or
//! says none did in time. The recipient has the sender's address with it, to answer by.
//!
//! A permission reaches only the bottles whose repos are at the sender's repo's directory or beneath
//! it (reaches): a thread of ~/work's messages those of ~/work/app, and not those of ~/personal/app.
//! An address reaches whoever it's from, wherever its repo is, so whoever is asked can answer.
//!
//! An address can also be bottle's own, SNAPSHOT's, issued with the event that asks the agent to get
//! ready for a snapshot (threads/pause.rs). A message to it isn't delivered, but goes to whoever is
//! listening for the bottle's answer. With no one, it's refused.
//!
//! ssh is only ever to a bottle it was granted, by the address it was granted at, and to that very
//! one: a bottle made again since has another id.

use std::collections::BTreeMap;
use std::fmt;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::addresses;
use crate::control::Bind;
use crate::log::log;
use crate::machines::{self, Cli, Exec};
use crate::task::Task;

/// How long a message waits for its bottle's session to take it, and how much longer the exec that
/// waits is given.
const DELIVERY_TIMEOUT: u64 = 10;
const DELIVERY_GRACE: u64 = 15;

const SSHD: &str = "mkdir -p /run/sshd && exec /usr/sbin/sshd -i -e";

/// The bottles that bottle serve answers.
pub trait Bound {
    /// The bottle bound as `name`, if it's bound.
    fn bound(&self, name: &str) -> Option<Arc<Bind>>;
    /// Every bottle bound, by name.
    fn all(&self) -> Vec<Arc<Bind>>;
    /// `text`, said to the snapshot address by the bottle `name`, to whoever is listening for it
    /// (control's Listen); whether anyone was.
    fn answer(&self, name: &str, text: &str) -> bool;
}

/// Why a message wasn't delivered. Its text is for the sender, and names no more than it sent to.
#[derive(Debug)]
pub enum Undelivered {
    /// To bottle's own address, which no one is listening at.
    NotAsking(String),
    ToItself,
    /// There's no such bottle, or the sender may not reach it: it isn't said which.
    NoneReached(String),
    TimedOut(String),
    /// No session took it in time.
    NotTaken(String),
    Failed {
        to: String,
        why: String,
    },
}

impl fmt::Display for Undelivered {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Undelivered::NotAsking(to) => write!(f, "{to} isn't asking anything of you now"),
            Undelivered::ToItself => write!(f, "a bottle can't send a message to itself"),
            Undelivered::NoneReached(to) => write!(f, "no running bottle you can reach as {to}"),
            Undelivered::TimedOut(to) => write!(f, "couldn't reach {to} to deliver the message"),
            Undelivered::NotTaken(to) => write!(
                f,
                "{to} has no session that took the message within {DELIVERY_TIMEOUT}s"
            ),
            Undelivered::Failed { to, why } => write!(f, "couldn't deliver to {to}: {why}"),
        }
    }
}

/// What runs `argv` in `bottle`'s machine as `user`, its stdin attached. Only if it's running: what
/// one bottle asks of another is no reason to start it.
fn exec_command(
    task: &Task,
    bottle: &Bind,
    argv: &[String],
    user: &str,
) -> Result<Command, String> {
    let cli = Cli::on(&bottle.runner, task);
    let how = Exec {
        user: Some(user),
        if_running: true,
        ..Exec::default()
    };
    machines::exec_command(&bottle.machine, argv, &how, &cli)
}

/// Hands `text` from `sender` to the bottle `to` reaches, as an event from `sender` (its address,
/// issued to the recipient, so it can answer): returns once the recipient's session has taken it.
pub fn send(
    task: &Task,
    bound: &dyn Bound,
    sender: &Bind,
    to: &str,
    text: &str,
) -> Result<(), Undelivered> {
    let named = if addresses::is_one(to) {
        addresses::target(to, &sender.bottle)
    } else {
        sender
            .permissions
            .iter()
            .any(|p| p == "message-any")
            .then(|| to.to_string())
            .filter(|to| {
                *to == sender.bottle || bound.bound(to).is_some_and(|there| reaches(sender, &there))
            })
    };
    if addresses::is_one(to) && named.as_deref() == Some(addresses::SNAPSHOT) {
        if !bound.answer(&sender.bottle, text) {
            return Err(Undelivered::NotAsking(to.into()));
        }
        log!(
            "bottle.daemon",
            "{}: answered the snapshot ask",
            sender.bottle
        );
        return Ok(());
    }
    if named.as_deref() == Some(sender.bottle.as_str()) {
        return Err(Undelivered::ToItself);
    }
    // The same whether there's no such bottle or the sender may not reach it: a refusal gives
    // nothing away.
    let Some(recipient) = named.and_then(|n| bound.bound(&n)) else {
        return Err(Undelivered::NoneReached(to.into()));
    };
    let failed = |why: String| Undelivered::Failed { to: to.into(), why };
    let reply_to =
        addresses::address(&sender.bottle, &recipient.bottle).map_err(|e| failed(e.to_string()))?;
    let send = addresses::send(&reply_to, DELIVERY_TIMEOUT);
    let mut command =
        exec_command(task, &recipient, &send, "genie").map_err(|e| failed(e.to_string()))?;
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| failed(e.to_string()))?;
    let _ = child.stdin.take().unwrap().write_all(text.as_bytes());
    // Read as it comes: one that says a lot would otherwise wait for it to be read, and never exit.
    let mut stderr = child.stderr.take().unwrap();
    let said = std::thread::spawn(move || {
        let mut said = String::new();
        let _ = stderr.read_to_string(&mut said);
        said
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None)
                if started.elapsed() > Duration::from_secs(DELIVERY_TIMEOUT + DELIVERY_GRACE) =>
            {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Undelivered::TimedOut(to.into()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(failed(e.to_string())),
        }
    };
    if status.code() == Some(addresses::NOT_TAKEN) {
        return Err(Undelivered::NotTaken(to.into()));
    }
    if !status.success() {
        let said = said.join().unwrap_or_default();
        let why = if said.trim().is_empty() {
            format!("exit {}", status.code().unwrap_or(-1))
        } else {
            said.trim().to_string()
        };
        return Err(failed(why));
    }
    log!(
        "bottle.daemon",
        "{}: delivered a message from {}",
        recipient.bottle,
        sender.bottle
    );
    Ok(())
}

/// The bottle `bottle` was granted ssh to at `address`; else why there's none.
fn granted(bound: &dyn Bound, bottle: &Bind, address: &str) -> Result<Arc<Bind>, String> {
    let Some(grant) = bottle.ssh.iter().find(|g| g.address == address) else {
        return Err(format!("{} may ssh to nothing there", bottle.bottle));
    };
    bound
        .bound(&grant.bottle)
        .filter(|b| b.id == grant.id)
        .ok_or_else(|| {
            format!(
                "bottle {}, which it may ssh to as {}, isn't running",
                grant.bottle, grant.name
            )
        })
}

/// Why there's no ssh.
pub enum NoSsh {
    /// There's nothing there for it.
    Refused(String),
    Failed(String),
}

/// What runs sshd, a connection's on its stdin and stdout, in the bottle `bottle` was granted ssh to
/// at `address`, wherever it runs.
pub fn sshd(
    task: &Task,
    bound: &dyn Bound,
    bottle: &Bind,
    address: &str,
) -> Result<Command, NoSsh> {
    let there = granted(bound, bottle, address).map_err(NoSsh::Refused)?;
    exec_command(task, &there, &["sh", "-c", SSHD].map(String::from), "root").map_err(NoSsh::Failed)
}

/// Whether the permissions `bottle` has reach `there`: its repo is where `bottle`'s is, or beneath it.
/// Where one's repo isn't known, it reaches none.
fn reaches(bottle: &Bind, there: &Bind) -> bool {
    let path = there.path.as_deref().unwrap_or(Path::new("/"));
    (bottle.path.as_ref()).is_some_and(|from| path.starts_with(from))
}

/// A running bottle, as another that may list them sees it.
#[derive(Debug, Serialize)]
pub struct Peer {
    pub labels: BTreeMap<String, String>,
    pub name: String,
    pub repo: Option<String>,
}

/// The other running bottles it reaches, for one with the list-bottles permission; None without it.
pub fn others(bound: &dyn Bound, bottle: &Bind) -> Option<Vec<Peer>> {
    if !bottle.permissions.iter().any(|p| p == "list-bottles") {
        return None;
    }
    let others = bound
        .all()
        .into_iter()
        .filter(|b| b.bottle != bottle.bottle && reaches(bottle, b));
    let peers = others.map(|b| Peer {
        labels: b.labels.clone(),
        name: b.bottle.clone(),
        repo: b.repo.clone(),
    });
    Some(peers.collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::Grant;
    use crate::machines::LOCAL;
    use crate::task::tests::unwatched;

    /// Bottles bound: none; and who's listening for the snapshot address, the answers it's heard.
    struct Nobody(Option<std::cell::RefCell<Vec<(String, String)>>>);

    impl Bound for Nobody {
        fn bound(&self, _: &str) -> Option<Arc<Bind>> {
            None
        }
        fn all(&self) -> Vec<Arc<Bind>> {
            Vec::new()
        }
        fn answer(&self, name: &str, text: &str) -> bool {
            let Some(heard) = &self.0 else {
                return false;
            };
            heard.borrow_mut().push((name.into(), text.into()));
            true
        }
    }

    fn bottle(name: &str) -> Bind {
        Bind {
            bottle: name.into(),
            machine: format!("m-{name}"),
            runner: LOCAL.into(),
            id: format!("id-{name}"),
            repos: Vec::new(),
            features: Vec::new(),
            permissions: Vec::new(),
            labels: Default::default(),
            repo: None,
            path: Some("/src/app".into()),
            ssh: Vec::new(),
        }
    }

    #[test]
    fn the_snapshot_address_goes_to_whoever_listens_from_its_holder_alone() {
        let _home = crate::tempdir::isolated();
        let (foo, bar) = (bottle("app-foo"), bottle("app-bar"));
        let to_foo = addresses::address(addresses::SNAPSHOT, "app-foo").unwrap();
        // No one listening: refused.
        let refused = send(&unwatched(), &Nobody(None), &foo, &to_foo, "snapshot").unwrap_err();
        assert!(matches!(refused, Undelivered::NotAsking(_)), "{refused}");
        let listening = Nobody(Some(Default::default()));
        // Another bottle can't answer by it: it isn't its address.
        let refused = send(&unwatched(), &listening, &bar, &to_foo, "snapshot").unwrap_err();
        assert!(matches!(refused, Undelivered::NoneReached(_)), "{refused}");
        send(&unwatched(), &listening, &foo, &to_foo, "snapshot").unwrap();
        assert_eq!(
            *listening.0.unwrap().borrow(),
            [("app-foo".to_string(), "snapshot".to_string())]
        );
    }

    /// These bottles bound, with no one listening.
    struct These(Vec<Arc<Bind>>);

    impl Bound for These {
        fn bound(&self, name: &str) -> Option<Arc<Bind>> {
            self.0.iter().find(|b| b.bottle == name).cloned()
        }
        fn all(&self) -> Vec<Arc<Bind>> {
            self.0.clone()
        }
        fn answer(&self, _: &str, _: &str) -> bool {
            false
        }
    }

    #[test]
    fn a_name_is_for_those_with_message_any_and_never_ones_own() {
        let _home = crate::tempdir::isolated();
        let mut foo = bottle("app-foo");
        let these = These(vec![Arc::new(bottle("app-bar"))]);
        let refused = send(&unwatched(), &these, &foo, "app-bar", "hello").unwrap_err();
        assert!(matches!(refused, Undelivered::NoneReached(_)), "{refused}");
        foo.permissions = vec!["message-any".into()];
        let refused = send(&unwatched(), &these, &foo, "app-gone", "hello").unwrap_err();
        assert!(matches!(refused, Undelivered::NoneReached(_)), "{refused}");
        let refused = send(&unwatched(), &these, &foo, "app-foo", "hello").unwrap_err();
        assert!(matches!(refused, Undelivered::ToItself), "{refused}");
    }

    #[test]
    fn permissions_reach_the_repos_at_and_beneath_its_own() {
        let _home = crate::tempdir::isolated();
        let at = |name: &str, path: Option<&str>| Bind {
            path: path.map(Into::into),
            permissions: vec!["list-bottles".into(), "message-any".into()],
            ..bottle(name)
        };
        let all = [
            at("home", Some("/home/me")),
            at("work", Some("/home/me/work")),
            at("work-too", Some("/home/me/work")),
            at("app", Some("/home/me/work/app")),
            at("workshop", Some("/home/me/workshop")),
            at("personal", Some("/home/me/personal/app")),
            at("unknown", None),
        ];
        let these = These(all.iter().cloned().map(Arc::new).collect());
        let listed = |from: &Bind| -> Vec<String> {
            let peers = others(&these, from).unwrap();
            peers.into_iter().map(|p| p.name).collect()
        };
        assert_eq!(
            listed(&all[0]),
            ["work", "work-too", "app", "workshop", "personal"]
        );
        assert_eq!(listed(&all[1]), ["work-too", "app"]);
        assert!(listed(&all[3]).is_empty());
        // Not known where it is, it reaches none; the broker, at /, reaches it too.
        assert!(listed(&all[6]).is_empty());
        assert_eq!(listed(&at("broker", Some("/"))).len(), all.len());
        // One out of reach is as one that isn't there.
        for to in ["personal", "home", "workshop", "unknown", "gone"] {
            let refused = send(&unwatched(), &these, &all[1], to, "hello").unwrap_err();
            assert!(matches!(refused, Undelivered::NoneReached(_)), "{refused}");
        }
    }

    #[test]
    fn ssh_reaches_the_bottle_granted_and_not_one_made_again_since() {
        let mut foo = bottle("app-foo");
        foo.ssh = vec![Grant {
            name: "sidecar".into(),
            bottle: "app-bar".into(),
            id: "id-app-bar".into(),
            address: "192.0.2.1".into(),
        }];
        let mut bar = bottle("app-bar");
        let there = These(vec![Arc::new(bar.clone())]);
        assert_eq!(
            granted(&there, &foo, "192.0.2.1").unwrap().bottle,
            "app-bar"
        );
        assert!(granted(&there, &foo, "192.0.2.2").is_err());
        assert!(granted(&there, &bar, "192.0.2.1").is_err());
        assert!(granted(&These(vec![]), &foo, "192.0.2.1").is_err());
        bar.id = "another".into();
        assert!(granted(&These(vec![Arc::new(bar)]), &foo, "192.0.2.1").is_err());
    }

    #[test]
    fn the_others_are_listed_for_those_who_may() {
        let mut foo = bottle("app-foo");
        let these = These(vec![Arc::new(foo.clone()), Arc::new(bottle("app-bar"))]);
        assert!(others(&these, &foo).is_none());
        foo.permissions = vec!["list-bottles".into()];
        let listed = others(&these, &foo).unwrap();
        assert_eq!(
            listed.iter().map(|p| &p.name).collect::<Vec<_>>(),
            ["app-bar"]
        );
    }
}
