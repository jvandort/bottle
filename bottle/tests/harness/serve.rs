//! bottle serve started as bottle starts it, and driven as bottle-runner and bottle drive it: what
//! serve.rs and credentials.rs test it with.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

pub struct Serve {
    pub dir: PathBuf,
    child: Child,
}

impl Serve {
    /// Started with `records` the bottles' records, which it reads as it starts.
    pub fn start(tag: &str, env: &[(&str, String)], records: Value) -> Serve {
        // Short: unix socket paths are.
        let dir = PathBuf::from(format!("/tmp/fs{tag}{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        for record in records.as_array().unwrap() {
            write_record(&dir.join("home"), record);
        }
        let log = fs::File::create(dir.join("serve.log")).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_bottle"));
        command
            .arg("serve")
            .arg("--control")
            .arg(dir.join("serve.sock"))
            .args(
                ["git", "messages", "bottles", "ssh", "credentials"]
                    .iter()
                    .flat_map(|s| {
                        [
                            "--service".to_string(),
                            format!("{s}={}", dir.join(format!("s/{s}.sock")).display()),
                        ]
                    }),
            )
            .env("BOTTLE_HOME", dir.join("home"))
            .stdin(Stdio::null())
            .stdout(log.try_clone().unwrap())
            .stderr(log);
        for (k, v) in env {
            command.env(k, v);
        }
        let child = command.spawn().unwrap();
        let serve = Serve { dir, child };
        serve.eventually("it answers", || {
            serve.control(json!({"op": "ping"})).is_some()
        });
        serve
    }

    pub fn eventually(&self, what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(
                Instant::now() < deadline,
                "{what}; its log:\n{}",
                self.log()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Whether it's exited, within 20 seconds.
    pub fn exits(&mut self) -> bool {
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if self.child.try_wait().unwrap().is_some() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    pub fn log(&self) -> String {
        fs::read_to_string(self.dir.join("serve.log")).unwrap_or_default()
    }

    /// Its answer to `message` on its control socket; None if it took none.
    pub fn control(&self, message: Value) -> Option<Value> {
        let mut s = UnixStream::connect(self.dir.join("serve.sock")).ok()?;
        s.write_all(format!("{message}\n").as_bytes()).ok()?;
        let mut line = String::new();
        BufReader::new(s).read_line(&mut line).ok()?;
        serde_json::from_str(&line).ok()
    }

    pub fn ok(&self, message: Value) {
        let answer = self.control(message.clone()).unwrap();
        assert_eq!(
            answer["ok"],
            true,
            "{message}: {answer}; its log:\n{}",
            self.log()
        );
    }

    /// `record` written, as bottle writes a bottle's record, and synced to, as bottle then has it: the
    /// bottle answered.
    pub fn bind(&self, record: Value) {
        write_record(&self.dir.join("home"), &record);
        self.ok(json!({"op": "sync", "bottle": record["name"]}));
    }

    /// Bottle `name`'s record deleted, and synced to.
    pub fn release(&self, name: &str) {
        remove_record(&self.dir.join("home"), name);
        self.ok(json!({"op": "sync"}));
    }

    /// A connection `machine`'s guest opened to `address`:`port`, as bottle-runner gives it here, to
    /// carry on.
    pub fn connect(
        &self,
        service: &str,
        address: [u8; 4],
        port: u16,
        name: Option<&str>,
        tls: bool,
        machine: &str,
    ) -> UnixStream {
        let mut s = UnixStream::connect(self.dir.join(format!("s/{service}.sock"))).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        s.write_all(&header(address, port, name, tls, machine))
            .unwrap();
        s
    }

    /// A connection `machine`'s guest opened to `address`:`port`, as bottle-runner gives it here; what
    /// came back.
    #[allow(clippy::too_many_arguments)]
    pub fn flow(
        &self,
        service: &str,
        address: [u8; 4],
        port: u16,
        name: Option<&str>,
        tls: bool,
        machine: &str,
        sent: &[u8],
    ) -> Vec<u8> {
        let mut s = UnixStream::connect(self.dir.join(format!("s/{service}.sock"))).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        s.write_all(&header(address, port, name, tls, machine))
            .unwrap();
        // One it answers nothing, it may have hung up on already.
        let _ = s.write_all(sent);
        // Done sending, as a client that's said all it will says so; but for one whose TLS
        // bottle serve carries on, where that would be the end of the conversation.
        if service != "credentials" {
            let _ = s.shutdown(std::net::Shutdown::Write);
        }
        let mut answer = Vec::new();
        let _ = s.read_to_end(&mut answer);
        answer
    }
}

impl Drop for Serve {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// A PROXY protocol v2 header, as bottle-runner writes one.
pub fn header(
    address: [u8; 4],
    port: u16,
    name: Option<&str>,
    tls: bool,
    machine: &str,
) -> Vec<u8> {
    let mut fields = Vec::new();
    let mut field = |kind: u8, value: &[u8]| {
        fields.push(kind);
        fields.extend((value.len() as u16).to_be_bytes());
        fields.extend(value);
    };
    if let Some(name) = name {
        field(0x02, name.as_bytes());
    }
    if tls {
        field(0x20, &[1, 0, 0, 0, 0]);
    }
    field(0xE0, machine.as_bytes());
    let mut body = vec![10, 0, 0, 2];
    body.extend(address);
    body.extend(40000u16.to_be_bytes());
    body.extend(port.to_be_bytes());
    body.extend(fields);
    let mut out = b"\r\n\r\n\x00\r\nQUIT\n".to_vec();
    out.extend([0x21, 0x11]);
    out.extend((body.len() as u16).to_be_bytes());
    out.extend(body);
    out
}

/// A ready bottle's record, as bottle writes one, its machine its name: what bottle serve makes of it
/// is as `extra` says, which takes what bottle serve is told of a bottle (control::Bind). A repo's
/// git_dir is the repo it's mounted from, as its mount's is, and `repo` is the name of the first
/// one's, or of a repo that's gone, which `path` says the path of instead. `zone` is its zone's
/// directory, if that isn't its first repo's.
pub fn record(bottle: &str, extra: Value) -> Value {
    let field = |k: &str, default: Value| extra.get(k).cloned().unwrap_or(default);
    let mut mounts: Vec<Value> = field("repos", json!([]))
        .as_array()
        .unwrap()
        .iter()
        .map(|served| {
            let at = served["at"].as_str().unwrap();
            let repo = match served["git_dir"].as_str() {
                Some(git_dir) => git_dir.strip_suffix("/.git").unwrap_or(git_dir).to_string(),
                None => "/gone/repo".to_string(),
            };
            let remotes: Vec<Value> = served["remotes"]
                .as_array()
                .unwrap()
                .iter()
                .map(|spec| remote(spec.as_str().unwrap()))
                .collect();
            json!({"path": format!("/{at}"), "repo": repo, "branch": null, "commit": "",
                   "remotes": remotes, "at": at})
        })
        .collect();
    let gone = extra.get("repo").and_then(Value::as_str);
    let gone = gone.map(|repo| format!("/gone/{repo}"));
    if let Some(repo) = extra["path"].as_str().map(String::from).or(gone) {
        assert!(
            mounts.is_empty(),
            "a bottle with repos is named after its first"
        );
        mounts.push(json!({"path": "/w", "repo": repo, "branch": null,
                           "commit": "", "remotes": [], "at": "w"}));
    }
    json!({"name": bottle, "id": field("id", json!("1")), "image": "base", "created": 0.0,
           "status": field("status", json!("ready")), "features": field("features", json!([])),
           "spec": {"memory": "1G", "permissions": field("permissions", json!([])),
                    "labels": field("labels", json!({}))},
           "mounts": mounts, "context": "", "runner": field("runner", json!("local")),
           "ssh": field("ssh", json!([])), "network_version": 0, "last_active": 0.0,
           "zone": field("zone", Value::Null)})
}

/// A remote as a record keeps it, from its spec, NAME:fetch=VIEW[,push=NS], unchecked.
fn remote(spec: &str) -> Value {
    let (name, rest) = spec.split_once(':').unwrap();
    let mut remote = json!({"name": name, "fetch": "", "push": null});
    for item in rest.split(',') {
        let (k, v) = item.split_once('=').unwrap();
        remote[k] = json!(v);
    }
    remote
}

/// Where bottle `name`'s record is in bottle home `home`: a thread's of its own.
fn record_path(home: &Path, name: &str) -> PathBuf {
    home.join("r")
        .join(name)
        .join("bottles")
        .join(format!("{name}.json"))
}

/// `record` written in bottle home `home`.
pub fn write_record(home: &Path, record: &Value) {
    let path = record_path(home, record["name"].as_str().unwrap());
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, record.to_string()).unwrap();
}

/// A zone called `name` at `path`, with a thread for each of `threads`, its bottle named as given,
/// written in bottle home `home`.
pub fn write_zone(home: &Path, name: &str, path: &str, threads: &[(&str, &str)]) {
    let dir = home.join(super::Repo::at(name, Path::new(path)).key());
    fs::create_dir_all(&dir).unwrap();
    let record = json!({"name": name, "path": path, "plain": true});
    fs::write(dir.join("repo.json"), record.to_string()).unwrap();
    for (created, (thread, bottle)) in threads.iter().enumerate() {
        let slot = dir.join(thread).join("1");
        fs::create_dir_all(&slot).unwrap();
        let record = json!({"name": thread, "bottle": bottle, "created": created * 60,
                            "base": null, "settings": {}, "sidecar": null});
        fs::write(slot.join("thread.json"), record.to_string()).unwrap();
        std::os::unix::fs::symlink("1", dir.join(thread).join("current")).unwrap();
    }
}

/// Bottle `name`'s record deleted from bottle home `home`.
pub fn remove_record(home: &Path, name: &str) {
    fs::remove_file(record_path(home, name)).unwrap();
}
