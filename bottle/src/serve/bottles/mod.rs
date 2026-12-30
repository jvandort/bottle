//! The bottles service: for a bottle with the message-zone permission, `GET http://bottle.internal/`, the
//! threads it reaches, in their zones (threads::within); and for any, `GET
//! http://bottle.internal/thread`, its own as others are told of it, `POST
//! http://bottle.internal/activity`, its agent at work (activity.rs), whatever the body says, and
//! `POST http://bottle.internal/typing`, someone typing at its Claude, which counts only while a
//! snapshot is due (activity::typing). `POST http://bottle.internal/claims` with `{"link": ...}` has
//! its thread claim that (threads::claim), and DELETE no longer, each answered with what it claims.
//! `PUT http://bottle.internal/goal` with `{"goal": ...}` says what its thread is for (threads::set_goal).

use std::os::unix::net::UnixStream;

use bottle_engine::threads::{self, Refused};

use super::http;
use super::service::{Caller, Flow, Service};

/// The bottles service.
pub struct Bottles;

impl Service for Bottles {
    fn serve(&self, caller: &Caller, stream: UnixStream) -> Flow {
        // An event's body is read past, unread: it says nothing that counts.
        let (head, body, mut writer) = match http::read_request(stream, 64 * 1024) {
            Ok(request) => request,
            Err(outcome) => return Flow::new("bottles", outcome),
        };
        let path = head.path_and_query().0;
        if path == "/claims" && ["POST", "DELETE"].contains(&head.method.as_str()) {
            return claims(caller, head.method == "POST", &body, &mut writer);
        }
        if path == "/goal" && head.method == "PUT" {
            return goal(caller, &body, &mut writer);
        }
        self.answer(caller, &head, path, &mut writer)
    }
}

impl Bottles {
    /// Answers a request read whole, for `path`.
    pub fn answer(
        &self,
        caller: &Caller,
        head: &http::Head,
        path: &str,
        mut writer: &mut UnixStream,
    ) -> Flow {
        if head.method == "POST" && path == "/activity" {
            return match bottle_engine::activity::record(&caller.bottle.bind.bottle) {
                Ok(()) => {
                    http::respond(&mut writer, 204, "No Content", b"", "text/plain");
                    Flow::new("bottles", "activity")
                }
                Err(e) => {
                    http::respond(
                        &mut writer,
                        500,
                        "Internal Server Error",
                        format!("{e}\n").as_bytes(),
                        "text/plain",
                    );
                    Flow::new("bottles", "activity-failed")
                }
            };
        }
        if head.method == "POST" && path == "/typing" {
            return match bottle_engine::idle::typing(&caller.bottle.bind.bottle) {
                Ok(counted) => {
                    http::respond(&mut writer, 204, "No Content", b"", "text/plain");
                    Flow::new("bottles", if counted { "typing" } else { "typing-ignored" })
                }
                Err(e) => {
                    http::respond(
                        &mut writer,
                        500,
                        "Internal Server Error",
                        format!("{e}\n").as_bytes(),
                        "text/plain",
                    );
                    Flow::new("bottles", "typing-failed")
                }
            };
        }
        if head.method == "GET" && path == "/thread" {
            let thread = bottle_engine::peers::thread(caller.bound, &caller.bottle.bind);
            return json(thread, "thread", writer);
        }
        if head.method != "GET" || path != "/" {
            http::respond(
                &mut writer,
                405,
                "Method Not Allowed",
                b"GET / for the threads you reach, GET /thread for your own, POST /activity or /typing, POST or DELETE /claims, or PUT /goal\n",
                "text/plain",
            );
            return Flow::new("bottles", "bad-request");
        }
        let Some(threads) = bottle_engine::peers::threads(caller.bound, &caller.bottle.bind) else {
            http::respond(
                &mut writer,
                403,
                "Forbidden",
                b"listing threads needs the message-zone permission\n",
                "text/plain",
            );
            return Flow::new("bottles", "refused");
        };
        json(threads, "threads", writer)
    }
}

/// Answers with `what`, as JSON: its outcome `outcome`, if there's no error.
fn json(
    what: Result<impl serde::Serialize, String>,
    outcome: &'static str,
    writer: &mut UnixStream,
) -> Flow {
    let what = what.map(|w| serde_json::to_string(&w).expect("it's JSON"));
    answered(
        what.map_err(Refused::Failed),
        [outcome, outcome, "threads-failed"],
        writer,
    )
}

/// Claims what `body` links to for the caller's thread, or no longer does.
fn claims(caller: &Caller, claim: bool, body: &[u8], writer: &mut UnixStream) -> Flow {
    let bottle = &caller.bottle.bind.bottle;
    let claimed = match said(body, "link") {
        None => Err(Refused::Asked(r#"it takes {"link": "https://..."}"#.into())),
        Some(link) if claim => threads::claim(bottle, &link),
        Some(link) => threads::unclaim(bottle, &link),
    };
    let outcomes = [
        if claim { "claimed" } else { "unclaimed" },
        "claim-refused",
        "claim-failed",
    ];
    let claimed = claimed.map(|claims| serde_json::json!({ "claims": claims }).to_string());
    answered(claimed, outcomes, writer)
}

/// Says what the caller's thread is for, as `body` has it.
fn goal(caller: &Caller, body: &[u8], writer: &mut UnixStream) -> Flow {
    let set = match said(body, "goal") {
        None => Err(Refused::Asked(r#"it takes {"goal": "..."}"#.into())),
        Some(goal) => threads::set_goal(&caller.bottle.bind.bottle, &goal),
    };
    let set = set.map(|goal| serde_json::json!({ "goal": goal }).to_string());
    answered(set, ["goal", "goal-refused", "goal-failed"], writer)
}

/// The text `body`, a JSON object, has as `key`.
fn said(body: &[u8], key: &str) -> Option<String> {
    let body: serde_json::Value = serde_json::from_slice(body).ok()?;
    body[key].as_str().map(String::from)
}

/// Answers with what's `done`, as JSON, or why it isn't. Its outcome is one of `outcomes`: done,
/// refused, and failed.
fn answered(
    done: Result<String, Refused>,
    outcomes: [&'static str; 3],
    writer: &mut UnixStream,
) -> Flow {
    let (status, reason, text, outcome) = match done {
        Ok(now) => (200, "OK", now, outcomes[0]),
        Err(Refused::Asked(why)) => (400, "Bad Request", why, outcomes[1]),
        Err(Refused::Failed(why)) => (500, "Internal Server Error", why, outcomes[2]),
    };
    let kind = if status == 200 {
        "application/json"
    } else {
        "text/plain"
    };
    http::respond(writer, status, reason, format!("{text}\n").as_bytes(), kind);
    Flow::new("bottles", outcome)
}
