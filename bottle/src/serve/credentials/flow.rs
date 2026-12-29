//! A bottle's request to a credential's host: read, checked against its rules, its credential put in, sent on.

use std::io::Write;

use std::collections::BTreeMap;
use std::io::BufReader;
use std::os::unix::net::UnixStream;

use serde_json::json;

use crate::serve::Bottle;
use crate::serve::http::{self, Refused};
use crate::serve::proxy::Header;
use crate::serve::service::Flow;
use bottle_engine::credentials::{Given, Injection, Refusal};
use bottle_engine::log::log;

use super::upstream::{allowed, open, relay_tls, status_of};
use super::{HOP_HEADERS, MAX_BODY_BYTES};

/// A request inside a credential's host's TLS, made ready for the host.
pub(super) struct Request {
    method: String,
    /// What's sent on: its head, and its body if a rewrite read it.
    upstream: Vec<u8>,
    path: String,
    injected: bool,
    /// It asks to keep the connection as something else.
    upgrade: bool,
}

/// Is the far end of `stream`, a flow bottle-vm gave here unwrapped, for `injection`'s host.
pub fn serve(bottle: &Bottle, injection: &Injection, header: &Header, stream: UnixStream) -> Flow {
    let name = header.name.clone().unwrap_or_default();
    let mut served = Flow {
        to: "-".into(),
        outcome: "ok".into(),
        status: None,
        up: 0,
        down: 0,
        injected: false,
    };
    let _ = stream.set_read_timeout(Some(http::HEADER_TIMEOUT));
    let Ok(read) = stream.try_clone() else {
        served.outcome = "error".into();
        return served;
    };
    let mut reader = BufReader::new(read);
    let mut writer = match stream.try_clone() {
        Ok(writer) => writer,
        Err(_) => {
            served.outcome = "error".into();
            return served;
        }
    };
    let result = (|| -> Result<(), Refused> {
        let request = inside(
            bottle,
            &name,
            header.port,
            injection,
            &mut reader,
            &mut writer,
        )?;
        served.injected = request.injected;
        let addresses = allowed(&name, header.port)?;
        let (ip, conn, tcp) = open(&name, header.port, &addresses)?;
        served.to = ip.to_string();
        let _ = stream.set_read_timeout(None);
        let mut peek = Vec::new();
        // What the bottle sent past the head, already read: the start of the rest.
        let buffered = reader.buffer().to_vec();
        let (up, down) = relay_tls(
            &stream,
            conn,
            tcp,
            &request.upstream,
            &buffered,
            request.upgrade,
            &mut peek,
        )
        .map_err(|_| Refused {
            status: None,
            reason: String::new(),
            outcome: "error",
            body: None,
            content_type: "",
        })?;
        served.up = up;
        served.down = down;
        served.status = status_of(&peek);
        // Each route, and whether it took the credential: what a feature's allow list is made from.
        log!(
            "bottle.egress",
            "{} {} https://{name}{} {} {}",
            bottle.bind.bottle,
            request.method,
            request.path,
            if request.injected {
                "credential"
            } else {
                "passed"
            },
            served.status.as_deref().unwrap_or("-")
        );
        Ok(())
    })();
    if let Err(refused) = result {
        served.outcome = refused.outcome.into();
        // Answered in plain http: bottle-vm wraps it for the bottle, which spoke TLS.
        http::respond_refused(&mut writer, &refused);
    }
    served
}

/// The request the bottle sent inside TLS terminated for host `name`, made ready for the host: its
/// head, and its body too when a rewrite reads it for the stand-in.
pub(super) fn inside(
    bottle: &Bottle,
    name: &str,
    port: u16,
    injection: &Injection,
    reader: &mut BufReader<UnixStream>,
    writer: &mut UnixStream,
) -> Result<Request, Refused> {
    let head = http::read_head(reader)?;
    let (scheme, authority, path, query) = split_target(&head.target);
    if head.method == "CONNECT"
        || scheme.is_some_and(|s| s != "https")
        || authority
            .as_deref()
            .is_some_and(|a| host_of(a) != name.to_lowercase())
    {
        return Err(Refused::bad_request());
    }
    let path = if path.is_empty() {
        "/".to_string()
    } else {
        path
    };
    let logged = if query.is_empty() {
        path.clone()
    } else {
        format!("{path}?{query}")
    };
    let headers = head.headers();
    let asked: Vec<(String, String)> = head
        .lines
        .iter()
        .map(|l| {
            let value = l.split_once(':').map_or("", |(_, v)| v);
            (http::name_of(l), value.to_string())
        })
        .collect();
    let refuse = |why: Refusal| {
        let (message, outcome) = match why {
            Refusal::Echoing => return Refused::new(405, "Method Not Allowed", "denied"),
            Refusal::BadPath => return Refused::bad_request(),
            Refusal::Forbidden(message) => (message, "forbidden"),
            Refusal::NotAllowed(message) => (message, "not-allowed"),
        };
        log!(
            "bottle.egress",
            "{} {} https://{name}{logged} {outcome} 403",
            bottle.bind.bottle,
            head.method
        );
        route_refused(&headers, &message, outcome)
    };
    let judged = injection
        .judge(name, &head.method, &path, &asked)
        .map_err(refuse)?;
    let body = match judged.reads_body() {
        true => Some(request_body(reader, writer, &headers)?),
        false => None,
    };
    let Given {
        mut dropped,
        set,
        body,
        injected,
    } = judged.given(body).map_err(refuse)?;
    // The Host header goes with the destination, so a request carrying a credential can't ask one
    // server to answer as another.
    dropped.push("host".into());
    dropped.extend(HOP_HEADERS.iter().map(|s| s.to_string()));
    if body.is_some() {
        // Read here, and sent whole.
        dropped.extend(["content-length", "transfer-encoding", "expect"].map(String::from));
    }
    let authority = if port == 443 {
        name.to_string()
    } else {
        format!("{name}:{port}")
    };
    let mut lines = vec![format!("Host: {authority}")];
    lines.extend(
        head.lines
            .iter()
            .filter(|l| !dropped.contains(&http::name_of(l)))
            .cloned(),
    );
    lines.extend(set.iter().map(|(name, value)| format!("{name}: {value}")));
    if let Some(body) = &body {
        lines.push(format!("Content-Length: {}", body.len()));
    }
    // A WebSocket (Develocity's test distribution) asks to keep the connection, as something else.
    // One with a body isn't asked for (a WebSocket's has none): what follows an upgrade's head waits
    // for the host to agree (relay_tls), and a host may want the body first.
    let bodiless = !headers.contains_key("transfer-encoding")
        && headers.get("content-length").is_none_or(|l| l == "0");
    let upgrade = bodiless
        && headers.contains_key("upgrade")
        && http::tokens(headers.get("connection").map_or("", String::as_str))
            .iter()
            .any(|t| t == "upgrade");
    lines.push(format!(
        "Connection: {}",
        if upgrade { "Upgrade" } else { "close" }
    ));
    let mut upstream: Vec<u8> = format!("{} {logged} {}\r\n", head.method, head.version)
        .chars()
        .map(|c| c as u8)
        .collect();
    for line in &lines {
        upstream.extend(line.chars().map(|c| c as u8));
        upstream.extend(b"\r\n");
    }
    upstream.extend(b"\r\n");
    if let Some(body) = &body {
        upstream.extend(body);
    }
    Ok(Request {
        method: head.method.clone(),
        upstream,
        path,
        injected,
        upgrade,
    })
}

/// A request target's scheme and authority (an absolute form's), path and query.
pub(super) fn split_target(target: &str) -> (Option<String>, Option<String>, String, String) {
    let (rest, query) = target.split_once('?').map_or((target, ""), |(r, q)| (r, q));
    let query = query.split('#').next().unwrap_or("").to_string();
    if let Some((scheme, after)) = rest.split_once("://")
        && !scheme.contains('/')
    {
        let (authority, path) = after
            .find('/')
            .map_or((after, ""), |i| (&after[..i], &after[i..]));
        return (
            Some(scheme.to_lowercase()),
            Some(authority.to_string()),
            path.to_string(),
            query,
        );
    }
    (None, None, rest.to_string(), query)
}

/// An authority's host, lowercase, without its port or user.
pub(super) fn host_of(authority: &str) -> String {
    let host = authority.rsplit('@').next().unwrap_or_default();
    let host = match host.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or_default(),
        None => host.split(':').next().unwrap_or_default(),
    };
    host.to_lowercase()
}

/// All of a request's body, by its Content-Length or chunked; refused past MAX_BODY_BYTES, or
/// when it isn't all there. A bottle waiting to be told to send it (100-continue) is told here.
pub(super) fn request_body(
    reader: &mut BufReader<UnixStream>,
    writer: &mut UnixStream,
    headers: &BTreeMap<String, String>,
) -> Result<Vec<u8>, Refused> {
    if http::tokens(headers.get("expect").map_or("", String::as_str))
        .iter()
        .any(|t| t == "100-continue")
    {
        let _ = writer.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
    }
    match http::read_body(reader, headers, MAX_BODY_BYTES) {
        Ok(Some(body)) => Ok(body),
        Ok(None) => Err(Refused::new(413, "Content Too Large", "bad-request")),
        Err(_) => Err(Refused::bad_request()),
    }
}

/// A 403 for a route a credential's feature refuses, saying so to whoever reads it: as JSON when
/// the request asked for it, in the fields API clients show (`message`, as GitHub's errors have it,
/// and Anthropic's `error.message`); else as text, which git shows as the remote's message.
pub(super) fn route_refused(
    headers: &BTreeMap<String, String>,
    message: &str,
    outcome: &'static str,
) -> Refused {
    let wants_json = |h: &str| headers.get(h).is_some_and(|v| v.contains("json"));
    let (body, content_type) = if wants_json("accept") || wants_json("content-type") {
        let body = json!({"type": "error", "error": {"type": "permission_error", "message": message}, "message": message});
        (format!("{body}\n").into_bytes(), "application/json")
    } else {
        (format!("{message}\n").into_bytes(), "text/plain")
    };
    Refused {
        status: Some(403),
        reason: "Forbidden".into(),
        outcome,
        body: Some(body),
        content_type,
    }
}

// --- the host -----------------------------------------------------------------------
