//! The messages service: messages between bottles, a POST to http://messages.bottle.internal/ of
//! {"to": ..., "text": ...}, sent to whom its address, or its permission, lets it.
//!
//! Who may write to whom, and how a message is delivered, is peers.rs's.

use std::os::unix::net::UnixStream;

use serde_json::Value;

use super::http;
use super::service::{Caller, Flow, Service};
use bottle_engine::peers::{self, Undelivered};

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
        match peers::send(
            &crate::serve::task(),
            caller.bound,
            &caller.bottle.bind,
            &message.to,
            &message.text,
        ) {
            Ok(()) => {
                http::respond(&mut writer, 200, "OK", b"delivered\n", "text/plain");
                Flow::new("messages", "message")
            }
            Err(why) => {
                let (code, reason) = status(&why);
                http::respond(
                    &mut writer,
                    code,
                    reason,
                    format!("{why}\n").as_bytes(),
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

/// The HTTP status, and its reason, that says why a message wasn't delivered.
fn status(why: &Undelivered) -> (u16, &'static str) {
    match why {
        Undelivered::NotAsking(_) | Undelivered::NoneTaken(_) => (409, "Conflict"),
        Undelivered::ToItself => (400, "Bad Request"),
        Undelivered::NoneReached(_) => (404, "Not Found"),
        Undelivered::TimedOut(_) | Undelivered::NotTaken(_) => (504, "Gateway Timeout"),
        Undelivered::Failed { .. } => (502, "Bad Gateway"),
    }
}
