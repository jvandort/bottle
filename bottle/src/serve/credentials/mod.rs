//! The credentials service: a bottle's requests to the hosts its credentials are for, sent on over
//! HTTPS connections bottle serve makes itself, with the credential where credentials.rs says.
//!
//! For those hosts and ports a bottle's machine routes its connections here, bottle-vm completing the
//! TLS handshake with a certificate from the machine's CA, which the bottle trusts for its
//! credentials' and cached hosts alone. bottle serve reads each request and sends it on over its own
//! verified TLS connection, to the addresses the host's name leads to (never the one the bottle
//! chose), private ones included but never this machine's own (loopback, link-local, multicast,
//! unspecified).

use std::os::unix::net::UnixStream;
use std::time::Duration;

use rustix::event::Timespec;

use super::service::{Caller, Flow, Service};

/// The credentials service: a bottle's flow to one of its credentials' hosts, over TLS bottle-vm
/// took off, with that credential put in.
pub struct Credentials;

impl Service for Credentials {
    fn serve(&self, caller: &Caller, stream: UnixStream) -> Flow {
        let header = caller.header;
        // A credential goes only on TLS, to a host and port one of the bottle's is for.
        let injection = match (&header.name, header.tls) {
            (Some(name), true) => caller
                .bottle
                .injections
                .iter()
                .find(|i| i.matches(name, header.port)),
            _ => None,
        };
        match injection {
            Some(injection) => serve(caller.bottle, injection, header, stream),
            None => Flow::new("-", "not-a-service"),
        }
    }
}

mod flow;
mod upstream;

pub use flow::serve;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// The most of a request's body read here, to put the credential in it.
const MAX_BODY_BYTES: usize = 1024 * 1024;
/// Hop-by-hop headers, for this connection only, never forwarded upstream.
const HOP_HEADERS: [&str; 4] = [
    "proxy-connection",
    "proxy-authorization",
    "connection",
    "keep-alive",
];
/// How much of a response is kept, to say its status.
const STATUS_PEEK: usize = 256;
/// How long a carried request waits on either side before it's given up.
const A_MINUTE: Timespec = Timespec {
    tv_sec: 60,
    tv_nsec: 0,
};
