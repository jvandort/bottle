//! The messages service: messages between bottles, a POST to http://messages.bottle.internal/ of
//! {"to": ..., "text": ...}, sent to whom its address, or its permission, lets it.
//!
//! A bottle sends a message to `to`: a bottle's name, or an address (addresses.rs). bottle serve hands
//! one out as the `from` of every message it delivers (the sender's address, issued to the
//! recipient), so a bottle can answer whoever wrote to it, and no one else. A bare name is for bottles
//! with the message-any permission, which start conversations.
//!
//! A message is delivered by `bottle-event send` in the recipient (the claude feature's channel),
//! which queues it and waits until its session takes it, or says none did in time (exit 75).
//!
//! An address can also be bottle's own, for answering what bottle asks: SNAPSHOT's, issued with the
//! event that asks the agent to get ready for a snapshot (threads/pause.rs). A message to it isn't
//! delivered, but goes to whoever is listening for the bottle's answer (control's Listen): with no
//! one, it's refused.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::http;
use super::service::{Bound, Caller, Flow, Service};
use super::{Bottle, exec_command};
use crate::addresses;
use crate::log::log;

/// How long a message waits for its bottle's session to take it, and how much longer the exec that
/// waits is given.
const DELIVERY_TIMEOUT: u64 = 10;
const DELIVERY_GRACE: u64 = 15;

/// The most of a message.
const MAX_MESSAGE: usize = 1024 * 1024;

/// The messages service.
pub struct Messages;

impl Service for Messages {
    fn serve(&self, caller: &Caller, stream: UnixStream) -> Flow {
        // Read past the most a message is, to say so of one a little over it.
        let (head, body, mut writer) = match http::read_request(stream, 2 * MAX_MESSAGE) {
            Ok(request) => request,
            Err(outcome) => return Flow::new("messages", outcome),
        };
        self.answer(caller, &head, head.path_and_query().0, &body, &mut writer)
    }
}

impl Messages {
    /// Answers a request read whole, for `path`.
    pub fn answer(
        &self,
        caller: &Caller,
        head: &http::Head,
        path: &str,
        body: &[u8],
        mut writer: &mut UnixStream,
    ) -> Flow {
        if head.method != "POST" || path != "/" {
            http::respond(
                &mut writer,
                405,
                "Method Not Allowed",
                b"POST a message to /: {\"to\": ..., \"text\": ...}\n",
                "text/plain",
            );
            return Flow::new("messages", "bad-message");
        }
        let message = match parse_message(body) {
            Ok(message) => message,
            Err(problem) => {
                http::respond(
                    &mut writer,
                    400,
                    "Bad Request",
                    format!("{problem}\n").as_bytes(),
                    "text/plain",
                );
                return Flow::new("messages", "bad-message");
            }
        };
        match deliver(caller.bound, caller.bottle, &message.to, &message.text) {
            Ok(()) => {
                http::respond(&mut writer, 200, "OK", b"delivered\n", "text/plain");
                Flow::new("messages", "message")
            }
            Err(refused) => {
                http::respond(
                    &mut writer,
                    refused.0,
                    refused.1,
                    format!("{}\n", refused.2).as_bytes(),
                    "text/plain",
                );
                Flow::new("messages", "undelivered")
            }
        }
    }
}

/// A message a bottle sends: to a destination, its text.
struct Message {
    to: String,
    text: String,
}

/// The message a body is, {"to": a destination, "text": the message}; else what's wrong with it.
fn parse_message(body: &[u8]) -> Result<Message, String> {
    if body.len() > MAX_MESSAGE {
        return Err(format!("a message is at most {MAX_MESSAGE} bytes"));
    }
    let Ok(message) = serde_json::from_slice::<Value>(body) else {
        return Err("a message is JSON: {\"to\": ..., \"text\": ...}".into());
    };
    let Some(fields) = message.as_object() else {
        return Err("a message is a JSON object: {\"to\": ..., \"text\": ...}".into());
    };
    let extra: Vec<&str> = fields
        .keys()
        .map(String::as_str)
        .filter(|k| !["to", "text"].contains(k))
        .collect();
    if !extra.is_empty() {
        return Err(format!(
            "a message has only to and text, not {}",
            extra.join(", ")
        ));
    }
    let Some(to) = message["to"].as_str().filter(|t| !t.trim().is_empty()) else {
        return Err("a message needs to: the address or bottle it's for".into());
    };
    let Some(text) = message["text"].as_str() else {
        return Err("a message needs text".into());
    };
    Ok(Message {
        to: to.into(),
        text: text.into(),
    })
}

/// Why a message wasn't delivered: an HTTP status, its reason, and what the sender is told.
pub type Undelivered = (u16, &'static str, String);

/// Hands `text` from `sender` to the bottle `to` reaches, as an event from `sender` (its address,
/// issued to the recipient, so it can answer): returns once the recipient's session has taken it.
pub fn deliver(
    bound: &dyn Bound,
    sender: &Bottle,
    to: &str,
    text: &str,
) -> Result<(), Undelivered> {
    let named = if addresses::is_one(to) {
        addresses::target(to, &sender.name)
    } else {
        sender
            .permissions
            .iter()
            .any(|p| p == "message-any")
            .then(|| to.to_string())
    };
    if addresses::is_one(to) && named.as_deref() == Some(addresses::SNAPSHOT) {
        if !bound.answer(&sender.name, text) {
            return Err((
                409,
                "Conflict",
                format!("{to} isn't asking anything of you now"),
            ));
        }
        log!(
            "bottle.daemon",
            "{}: answered the snapshot ask",
            sender.name
        );
        return Ok(());
    }
    if named.as_deref() == Some(sender.name.as_str()) {
        return Err((
            400,
            "Bad Request",
            "a bottle can't send a message to itself".into(),
        ));
    }
    // The same whether there's no such bottle or the sender may not reach it: a refusal gives
    // nothing away.
    let Some(recipient) = named.and_then(|n| bound.bound(&n)) else {
        return Err((
            404,
            "Not Found",
            format!("no running bottle you can reach as {to}"),
        ));
    };
    let reply_to = addresses::address(&sender.name, &recipient.name)
        .map_err(|e| (502, "Bad Gateway", format!("couldn't deliver to {to}: {e}")))?;
    let send = addresses::send(&reply_to, DELIVERY_TIMEOUT);
    let send: Vec<&str> = send.iter().map(String::as_str).collect();
    let mut command = exec_command(&recipient, &send, "genie")
        .map_err(|e| (502, "Bad Gateway", format!("couldn't deliver to {to}: {e}")))?;
    let child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn();
    let mut child =
        child.map_err(|e| (502, "Bad Gateway", format!("couldn't deliver to {to}: {e}")))?;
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
                return Err((
                    504,
                    "Gateway Timeout",
                    format!("couldn't reach {to} to deliver the message"),
                ));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err((502, "Bad Gateway", format!("couldn't deliver to {to}: {e}"))),
        }
    };
    if status.code() == Some(addresses::NOT_TAKEN) {
        return Err((
            504,
            "Gateway Timeout",
            format!("{to} has no session that took the message within {DELIVERY_TIMEOUT}s"),
        ));
    }
    if !status.success() {
        let said = said.join().unwrap_or_default();
        let why = if said.trim().is_empty() {
            format!("exit {}", status.code().unwrap_or(-1))
        } else {
            said.trim().to_string()
        };
        return Err((
            502,
            "Bad Gateway",
            format!("couldn't deliver to {to}: {why}"),
        ));
    }
    log!(
        "bottle.daemon",
        "{}: delivered a message from {}",
        recipient.name,
        sender.name
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bottles bound: none; and who's listening for the snapshot address, the answers it's heard.
    struct Nobody(Option<std::cell::RefCell<Vec<(String, String)>>>);

    impl Bound for Nobody {
        fn bound(&self, _: &str) -> Option<std::sync::Arc<Bottle>> {
            None
        }
        fn all(&self) -> Vec<std::sync::Arc<Bottle>> {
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

    fn bottle(name: &str) -> Bottle {
        Bottle {
            name: name.into(),
            machine: format!("m-{name}"),
            runner: String::new(),
            id: String::new(),
            repos: Vec::new(),
            permissions: Vec::new(),
            labels: Default::default(),
            repo: None,
            ssh: Vec::new(),
            injections: Vec::new(),
            forwards: Vec::new(),
        }
    }

    #[test]
    fn the_snapshot_address_goes_to_whoever_listens_from_its_holder_alone() {
        let _home = crate::tempdir::isolated();
        let (foo, bar) = (bottle("app-foo"), bottle("app-bar"));
        let to_foo = addresses::address(addresses::SNAPSHOT, "app-foo").unwrap();
        // No one listening: refused.
        let refused = deliver(&Nobody(None), &foo, &to_foo, "snapshot").unwrap_err();
        assert_eq!(refused.0, 409);
        let listening = Nobody(Some(Default::default()));
        // Another bottle can't answer by it: it isn't its address.
        let refused = deliver(&listening, &bar, &to_foo, "snapshot").unwrap_err();
        assert_eq!(refused.0, 404);
        deliver(&listening, &foo, &to_foo, "snapshot").unwrap();
        assert_eq!(
            *listening.0.unwrap().borrow(),
            [("app-foo".to_string(), "snapshot".to_string())]
        );
    }
}
