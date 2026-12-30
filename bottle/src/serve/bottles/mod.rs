//! The bottles service: for a bottle with the message-zone permission, `GET http://bottle.internal/`, the
//! threads it reaches, in their zones (threads::within); and for any, `POST
//! http://bottle.internal/activity`, its agent at work (activity.rs), whatever the body says, and
//! `POST http://bottle.internal/typing`, someone typing at its Claude, which counts only while a
//! snapshot is due (activity::typing).

use std::os::unix::net::UnixStream;

use super::http;
use super::service::{Caller, Flow, Service};

/// The bottles service.
pub struct Bottles;

impl Service for Bottles {
    fn serve(&self, caller: &Caller, stream: UnixStream) -> Flow {
        // An event's body is read past, unread: it says nothing that counts.
        let (head, _, mut writer) = match http::read_request(stream, 64 * 1024) {
            Ok(request) => request,
            Err(outcome) => return Flow::new("bottles", outcome),
        };
        self.answer(caller, &head, head.path_and_query().0, &mut writer)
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
        if head.method != "GET" || path != "/" {
            http::respond(
                &mut writer,
                405,
                "Method Not Allowed",
                b"GET / for the threads you reach, or POST /activity or /typing\n",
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
        let threads = match threads {
            Ok(threads) => serde_json::to_string(&threads).expect("threads are JSON"),
            Err(e) => {
                http::respond(
                    &mut writer,
                    500,
                    "Internal Server Error",
                    format!("{e}\n").as_bytes(),
                    "text/plain",
                );
                return Flow::new("bottles", "threads-failed");
            }
        };
        http::respond(
            &mut writer,
            200,
            "OK",
            format!("{threads}\n").as_bytes(),
            "application/json",
        );
        Flow::new("bottles", "threads")
    }
}
