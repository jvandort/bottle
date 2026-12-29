//! The git service: a bottle's repos' remotes, at http://git.bottle.internal/<mount>/<remote>, over
//! git's smart HTTP protocol, with `git http-backend`. What each remote is, what a fetch of it sees, and
//! what a push to it may do are remotes.rs's.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};

use super::http::{self, Head};
use super::service::{Caller, Flow, Service};
use bottle_engine::control::{NO_FETCH_THROUGH, Remote, Served};
use bottle_engine::log::log;
use bottle_engine::remotes::{self, Access, NoPush, Remotes};

/// Framing headers this sets itself, so a copy from the CGI program would duplicate them; Status is
/// the CGI way of setting the status line.
const CGI_DROP: [&str; 4] = [
    "status",
    "content-length",
    "connection",
    "transfer-encoding",
];

/// The most of a request's body read: a push's pack.
const MAX_BODY: usize = 64 * 1024 * 1024;

/// The git service.
#[derive(Clone, Default)]
pub struct Git {
    remotes: Remotes,
}

impl Service for Git {
    fn serve(&self, caller: &Caller, stream: UnixStream) -> Flow {
        let (head, body, mut writer) = match http::read_request(stream, MAX_BODY) {
            Ok(request) => request,
            Err(outcome) => return Flow::new("git", outcome),
        };
        let (path, query) = head.path_and_query();
        self.answer(caller, &head, path, query, &body, &mut writer)
    }
}

impl Git {
    /// Answers a request read whole, for `path`.
    pub fn answer(
        &self,
        caller: &Caller,
        head: &Head,
        path: &str,
        query: &str,
        body: &[u8],
        writer: &mut UnixStream,
    ) -> Flow {
        let Some((repo, remote, path_info)) = route(&caller.bottle.bind.repos, path) else {
            http::respond(writer, 404, "Not Found", b"no such remote\n", "text/plain");
            return Flow::new("git", "not-found");
        };
        let asked = Asked {
            path_info: &path_info,
            head,
            query,
            body,
        };
        Flow::new("git", answer(&self.remotes, repo, remote, &asked, writer))
    }
}

/// The repo, remote and rest of path a request is for (/<mount>/<remote>/...); None if none is
/// served there.
fn route<'a>(repos: &'a [Served], path: &str) -> Option<(&'a Served, &'a Remote, String)> {
    let rest = path.strip_prefix('/')?;
    // The longest `at` first, so a mount at /a/b isn't taken for one at /a.
    let mut by_length: Vec<&Served> = repos.iter().collect();
    by_length.sort_by_key(|r| std::cmp::Reverse(r.at.len()));
    for repo in by_length {
        let prefix = if repo.at.is_empty() {
            String::new()
        } else {
            format!("{}/", repo.at)
        };
        let Some(after) = rest.strip_prefix(&prefix) else {
            continue;
        };
        if repo.git_dir.is_none() {
            continue;
        }
        let (name, path_info) = after.split_once('/').unwrap_or((after, ""));
        if let Some(remote) = repo.remotes.iter().find(|r| r.name == name) {
            return Some((repo, remote, format!("/{path_info}")));
        }
    }
    None
}

/// A request for a remote: the path under it, its head, query and body.
struct Asked<'a> {
    path_info: &'a str,
    head: &'a Head,
    query: &'a str,
    body: &'a [u8],
}

/// Answers a request for `remote` of `repo`; an outcome for the log.
fn answer(
    remotes: &Remotes,
    repo: &Served,
    remote: &Remote,
    asked: &Asked,
    writer: &mut impl Write,
) -> String {
    let Asked {
        path_info,
        head,
        query,
        ..
    } = *asked;
    let git_dir = repo.git_dir.as_ref().expect("routed only with a repo");
    let push = path_info.contains("git-receive-pack") || query.contains("service=git-receive-pack");
    let served = if push {
        let lands = head.method == "POST";
        match remotes::push(repo, git_dir, remote, lands, |access| {
            http_backend(access, asked)
        }) {
            Err(why @ NoPush::ReadOnly(_)) => {
                http::respond(
                    writer,
                    403,
                    "Forbidden",
                    format!("{why}\n").as_bytes(),
                    "text/plain",
                );
                return "denied".into();
            }
            Err(why) => Err(why.to_string()),
            Ok(out) => Ok(out),
        }
    } else {
        // At the fetch's start, unless it said not to.
        let pull = path_info.contains("info/refs")
            && !head
                .headers()
                .contains_key(&NO_FETCH_THROUGH.to_lowercase());
        remotes
            .fetch(git_dir, remote, pull)
            .map(|access| http_backend(&access, asked))
    };
    let out = served.unwrap_or_else(|why| {
        log!("bottle.egress", "{why}");
        None
    });
    let Some(out) = out else {
        http::respond(
            writer,
            500,
            "Internal Server Error",
            b"git http-backend failed\n",
            "text/plain",
        );
        return "failed".into();
    };
    relay_cgi(&out, writer);
    if push { "pushed".into() } else { "ok".into() }
}

/// git http-backend on the request, as `access` says; its output, or None if it failed without any.
fn http_backend(access: &Access, asked: &Asked) -> Option<Vec<u8>> {
    let Asked {
        path_info,
        head,
        query,
        body,
    } = *asked;
    let headers = head.headers();
    let body = if headers.get("content-encoding").map(String::as_str) == Some("gzip") {
        let mut plain = Vec::new();
        flate2::read::GzDecoder::new(body)
            .read_to_end(&mut plain)
            .ok()?;
        plain
    } else {
        body.to_vec()
    };
    let mut command = Command::new("git");
    command
        .arg("http-backend")
        .env_clear()
        .env(
            "PATH",
            std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into()),
        )
        .env("HOME", std::env::var("HOME").unwrap_or_else(|_| "/".into()))
        .env("GIT_PROJECT_ROOT", &access.root)
        .env("GIT_HTTP_EXPORT_ALL", "1")
        .env("PATH_INFO", path_info)
        .env("REQUEST_METHOD", &head.method)
        .env("QUERY_STRING", query)
        .env(
            "CONTENT_TYPE",
            headers.get("content-type").map_or("", String::as_str),
        )
        .env("CONTENT_LENGTH", body.len().to_string())
        .env("REMOTE_ADDR", "bottle")
        .env("REMOTE_USER", "bottle");
    // What confines a push: every ref receive-pack resolves is under refs/namespaces/<this>/.
    // The pre-receive hook refuses a push without one, so an empty one is never passed.
    if let Some(namespace) = access.namespace.as_deref().filter(|n| !n.is_empty()) {
        command.env("GIT_NAMESPACE", namespace);
    }
    if let Some(protocol) = headers.get("git-protocol") {
        command.env("GIT_PROTOCOL", protocol);
    }
    command.env("GIT_CONFIG_COUNT", access.config.len().to_string());
    for (i, (key, value)) in access.config.iter().enumerate() {
        command
            .env(format!("GIT_CONFIG_KEY_{i}"), key)
            .env(format!("GIT_CONFIG_VALUE_{i}"), value);
    }
    command.envs(access.env.iter().map(|(k, v)| (k, v)));
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let mut stdin = child.stdin.take().unwrap();
    let feeding = std::thread::spawn(move || {
        let _ = stdin.write_all(&body);
    });
    let output = child.wait_with_output().ok()?;
    let _ = feeding.join();
    if !output.status.success() {
        // Once it has said its headers, a failure goes to the client as a 200 whose body stops
        // short, and the client can only say what it didn't get ("expected 'packfile'"). Why it
        // failed is in its stderr, so that's logged either way.
        log!(
            "bottle.egress",
            "git http-backend failed ({}, {} bytes out) on {} {path_info}: {}",
            output.status,
            output.stdout.len(),
            head.method,
            String::from_utf8_lossy(&output.stderr).trim()
        );
        if output.stdout.is_empty() {
            return None;
        }
    }
    Some(output.stdout)
}

/// A CGI response (headers, an empty line, the body) as an HTTP one.
fn relay_cgi(output: &[u8], writer: &mut impl Write) {
    let mut at = 0;
    let mut status = "200 OK".to_string();
    let mut headers = String::new();
    while at < output.len() {
        let end = output[at..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(output.len(), |i| at + i);
        let line: String = output[at..end].iter().map(|&b| b as char).collect();
        let line = line.trim_end_matches('\r');
        at = end + 1;
        if line.is_empty() {
            break;
        }
        let (name, value) = line.split_once(':').unwrap_or((line, ""));
        let (name, value) = (name.trim(), value.trim());
        if name.eq_ignore_ascii_case("status") {
            status = value.to_string();
        } else if !CGI_DROP.contains(&name.to_lowercase().as_str()) {
            headers.push_str(&format!("{name}: {value}\r\n"));
        }
    }
    let body = &output[at.min(output.len())..];
    let head = format!(
        "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = writer.write_all(head.as_bytes());
    let _ = writer.write_all(body);
    let _ = writer.flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_is_routed_to_the_longest_mount_it_names() {
        let served = |at: &str| Served {
            git_dir: Some("/r".into()),
            remotes: vec![Remote::parse("origin:fetch=upstream").unwrap()],
            at: at.into(),
        };
        let repos = [served("a"), served("a/b")];
        let (repo, remote, rest) = route(&repos, "/a/b/origin/info/refs").unwrap();
        assert_eq!(
            (repo.at.as_str(), remote.name.as_str(), rest.as_str()),
            ("a/b", "origin", "/info/refs")
        );
        assert!(route(&repos, "/c/origin").is_none());
        assert!(route(&repos, "other").is_none());
    }

    #[test]
    fn a_cgi_response_is_an_http_one() {
        let mut out = Vec::new();
        relay_cgi(b"Status: 404 Not Found\r\nContent-Type: text/plain\nContent-Length: 9\r\n\r\nnot here\n", &mut out);
        let out = String::from_utf8(out).unwrap();
        assert!(
            out.starts_with(
                "HTTP/1.1 404 Not Found\r\nContent-Type: text/plain\r\nContent-Length: 9\r\n"
            ),
            "{out}"
        );
        assert!(
            out.ends_with("Connection: close\r\n\r\nnot here\n"),
            "{out}"
        );
    }
}
