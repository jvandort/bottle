//! What bottle's user-facing tests share: bottle, run as a person runs it, in a directory of its
//! own, against stand-ins for what it runs (bottle-standin: bottle-runner, curl, ssh, macOS's `security`),
//! and the files bottle keeps, read as they are, without bottle's own code.
//!
//! Each test's [`Bottle`] has its own temporary directory with a repo in it to work in, its own
//! BOTTLE_HOME (so its own bottle serve, stopped when it's dropped), git's config isolated from the
//! user's, a bottle-runner whose machines are directories there, an empty Keychain, and no Obsidian.
#![allow(dead_code)]

use std::fs;
use std::io::{Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

mod serve;
// Each test binary uses what it does of these.
#[allow(unused_imports)]
pub use serve::{Serve, header, record, write_record, write_zone};

pub const BOTTLE: &str = env!("CARGO_BIN_EXE_bottle");
pub const STANDIN: &str = "the-egress-proxy-holds-the-real-one";

/// A program `cargo xtask test` built for these tests, at the path it gave in `var`.
pub fn given(var: &str) -> PathBuf {
    std::env::var_os(var).map(PathBuf::from).unwrap_or_else(|| {
        panic!(
            "${var} isn't set: these tests run with `cargo xtask test`, which builds what they run"
        )
    })
}

/// bottle-standin, as `cargo xtask test` built it.
pub fn standin() -> PathBuf {
    given("XTASK_BOTTLE_STANDIN")
}

/// git `args`, which must succeed; its stdout, trimmed.
pub fn git(args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// `path`, `-C`'d: git's arguments for a command in it.
pub fn git_in(path: &Path, args: &[&str]) -> String {
    let path = path.display().to_string();
    let mut all = vec!["-C", &path];
    all.extend(args);
    git(&all)
}

pub fn read_json(path: &Path) -> Option<Value> {
    fs::read_to_string(path)
        .ok()
        .map(|t| serde_json::from_str(&t).unwrap_or_else(|e| panic!("{}: {e}", path.display())))
}

pub fn write_json(path: &Path, value: &Value) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, serde_json::to_string_pretty(value).unwrap() + "\n").unwrap();
}

/// How a bottle command ended, and what it said.
#[derive(Debug)]
pub struct Out {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// A repo, as bottle names and keys it: its origin's name, else its directory's, and a hash of its
/// path (repos.rs).
pub struct Repo {
    pub name: String,
    pub path: PathBuf,
}

impl Repo {
    pub fn of(cwd: &Path) -> Repo {
        let toplevel = PathBuf::from(git_in(cwd, &["rev-parse", "--show-toplevel"]));
        let url = Command::new("git")
            .arg("-C")
            .arg(&toplevel)
            .args(["remote", "get-url", "origin"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        let from_url = url
            .trim_end_matches('/')
            .rsplit(['/', ':'])
            .next()
            .unwrap_or_default()
            .trim_end_matches(".git")
            .to_string();
        let name = if from_url.is_empty() {
            toplevel.file_name().unwrap().to_string_lossy().into_owned()
        } else {
            from_url
        };
        let name: String = name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || "._-".contains(c) {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        let name = name.trim_matches(|c| "-._".contains(c)).to_string();
        Repo {
            name: if name.is_empty() { "repo".into() } else { name },
            path: toplevel,
        }
    }

    /// One called `name` at `path`, a repo or not.
    pub fn at(name: &str, path: &Path) -> Repo {
        Repo {
            name: name.into(),
            path: path.into(),
        }
    }

    pub fn key(&self) -> String {
        format!("{}-{}", self.name, path_hash(&self.path))
    }
}

pub fn path_hash(path: &Path) -> String {
    Sha256::digest(path.as_os_str().as_encoded_bytes())[..4]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The slot `current` points at in `directory`, if anything's been written there.
pub fn current_slot(directory: &Path) -> Option<PathBuf> {
    fs::read_link(directory.join("current"))
        .ok()
        .map(|slot| directory.join(slot))
}

static NEXT: AtomicUsize = AtomicUsize::new(0);

pub struct Bottle {
    /// The test's own directory: short, as unix sockets' paths are, and resolved, as git says it.
    pub tmp: PathBuf,
    /// Its BOTTLE_HOME.
    pub home: PathBuf,
    /// The repo it works in, made with one commit on main.
    pub repo: PathBuf,
    /// The stand-in bottle-runner's state, for this machine.
    pub cli_state: PathBuf,
    pub env: Vec<(String, String)>,
}

impl Bottle {
    pub fn new() -> Bottle {
        let made = PathBuf::from(format!(
            "/tmp/ft{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&made);
        fs::create_dir_all(&made).unwrap();
        let tmp = made.canonicalize().unwrap();
        let bin = tmp.join("bin");
        fs::create_dir_all(&bin).unwrap();
        for name in ["bottle-runner", "curl", "security"] {
            std::os::unix::fs::symlink(standin(), bin.join(name)).unwrap();
        }
        let home = tmp.join("bottle-home");
        let cli_state = tmp.join("fake-cli").join("state.json");
        let s = |p: &Path| p.display().to_string();
        let env = vec![
            ("BOTTLE_HOME", s(&home)),
            ("BOTTLE_RUNNER", s(&bin.join("bottle-runner"))),
            ("FAKE_CLI_STATE", s(&cli_state)),
            ("BOTTLE_VM_HOME", s(&tmp.join("bottle-home"))),
            (
                "PATH",
                format!(
                    "{}:{}",
                    bin.display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            ),
            ("FAKE_KEYCHAIN", s(&tmp.join("keychain"))),
            // Never this machine's own Obsidian (a Mac's): not there to open, not running, its
            // vaults the test's; nor its clipboard.
            ("BOTTLE_OPEN", "no-such-opener".into()),
            ("BOTTLE_PGREP", "false".into()),
            ("BOTTLE_OSASCRIPT", "false".into()),
            ("BOTTLE_PBCOPY", "no-such-pbcopy".into()),
            ("BOTTLE_OBSIDIAN_CONFIG", s(&tmp.join("obsidian.json"))),
            ("GIT_CONFIG_GLOBAL", "/dev/null".into()),
            ("GIT_CONFIG_NOSYSTEM", "1".into()),
            ("GIT_AUTHOR_NAME", "Test".into()),
            ("GIT_AUTHOR_EMAIL", "test@example.com".into()),
            ("GIT_COMMITTER_NAME", "Test".into()),
            ("GIT_COMMITTER_EMAIL", "test@example.com".into()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        let mut bottle = Bottle {
            repo: PathBuf::new(),
            tmp,
            home,
            cli_state,
            env,
        };
        bottle.repo = bottle.make_repo("project");
        bottle
    }

    /// One whose repo has an agent, claude.
    pub fn with_agent() -> Bottle {
        let bottle = Bottle::new();
        bottle.ok(&["configure", "--feature=claude"]);
        bottle
    }

    pub fn set(&mut self, key: &str, value: impl Into<String>) {
        let value = value.into();
        self.env.retain(|(k, _)| k != key);
        self.env.push((key.into(), value));
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.env
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    /// A git command with the test's environment.
    pub fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(args)
            .envs(self.env.iter().cloned())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    pub fn make_repo(&self, name: &str) -> PathBuf {
        let repo = self.tmp.join(name);
        fs::create_dir_all(&repo).unwrap();
        self.git(&["init", "-q", "-b", "main", &repo.display().to_string()]);
        self.commit(&repo, "initial");
        repo
    }

    pub fn commit(&self, repo: &Path, message: &str) -> String {
        let repo = repo.display().to_string();
        self.git(&["-C", &repo, "commit", "-q", "--allow-empty", "-m", message]);
        self.git(&["-C", &repo, "rev-parse", "HEAD"])
    }

    fn command(&self, args: &[&str], cwd: Option<&Path>, env: &[(&str, &str)]) -> Command {
        let mut command = Command::new(BOTTLE);
        command
            .args(args)
            .current_dir(cwd.unwrap_or(&self.repo))
            .env_remove("BOTTLE_CLI")
            .envs(self.env.iter().cloned())
            .envs(env.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        command
    }

    /// bottle with `args`, in the repo, `input` its stdin (never this terminal: bottle would think
    /// it had one to ask on), and `env` beside the test's.
    pub fn run(&self, args: &[&str], cwd: Option<&Path>, input: &str, env: &[(&str, &str)]) -> Out {
        let mut child = self
            .command(args, cwd, env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let input = input.to_string();
        let writer = std::thread::spawn(move || {
            let _ = stdin.write_all(input.as_bytes());
        });
        let out = child.wait_with_output().unwrap();
        writer.join().unwrap();
        Out {
            code: out.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }

    pub fn bottle(&self, args: &[&str]) -> Out {
        self.run(args, None, "", &[])
    }

    pub fn with(&self, args: &[&str], env: &[(&str, &str)]) -> Out {
        self.run(args, None, "", env)
    }

    /// bottle with `args`, which must succeed: its stdout.
    pub fn ok(&self, args: &[&str]) -> String {
        let out = self.bottle(args);
        assert_eq!(out.code, 0, "bottle {args:?}: {}", out.stderr);
        out.stdout
    }

    pub fn ok_in(&self, cwd: &Path, args: &[&str]) -> String {
        let out = self.run(args, Some(cwd), "", &[]);
        assert_eq!(out.code, 0, "bottle {args:?}: {}", out.stderr);
        out.stdout
    }

    /// bottle with `args` on a pseudo-terminal, as a person runs it: for each step, once what bottle
    /// has written has its first part, the second typed. Its exit status, and all it wrote.
    pub fn on_terminal(&self, args: &[&str], steps: &[(&[u8], &[u8])]) -> (i32, String) {
        self.on_terminal_in(None, args, steps, &[])
    }

    pub fn on_terminal_in(
        &self,
        cwd: Option<&Path>,
        args: &[&str],
        steps: &[(&[u8], &[u8])],
        env: &[(&str, &str)],
    ) -> (i32, String) {
        let (master, slave) = terminal(24, 80);
        let mut command = self.command(args, cwd, env);
        command
            .env("TERM", "xterm-256color")
            .env("LINES", "24")
            .env("COLUMNS", "80")
            .stdin(Stdio::from(slave.try_clone().unwrap()))
            .stdout(Stdio::from(slave.try_clone().unwrap()))
            .stderr(Stdio::from(slave.try_clone().unwrap()));
        in_terminal(&mut command);
        let mut child = command.spawn().unwrap();
        drop(slave);
        let mut terminal = fs::File::from(master);
        let (mut out, mut steps) = (Vec::new(), steps.to_vec());
        let mut seen = 0;
        let deadline = Instant::now() + Duration::from_secs(20);
        // Until it's gone, and what it wrote with it: what it started (bottle serve) may keep the
        // terminal open.
        let mut gone = None;
        while Instant::now() < deadline {
            if gone.is_none() && child.try_wait().unwrap().is_some() {
                gone = Some(Instant::now());
            }
            if gone.is_some_and(|at| at.elapsed() > Duration::from_millis(300)) {
                break;
            }
            if readable(&terminal, 200) {
                let mut chunk = [0u8; 4096];
                match terminal.read(&mut chunk) {
                    Ok(0) | Err(_) => break, // the child's gone
                    Ok(n) => out.extend_from_slice(&chunk[..n]),
                }
            }
            // Each step waits for what it names in what came after the step before it typed, so a
            // prompt asked twice is answered twice, each time once it's there.
            while let Some((wait_for, typed)) = steps.first() {
                if !out[seen..].windows(wait_for.len()).any(|w| w == *wait_for) {
                    break;
                }
                for key in typed.iter() {
                    terminal.write_all(&[*key]).unwrap();
                    std::thread::sleep(Duration::from_millis(20));
                }
                seen = out.len();
                steps.remove(0);
            }
        }
        let code = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status.code().unwrap_or(-1);
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                break -1;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        (code, String::from_utf8_lossy(&out).replace("\r\n", "\n"))
    }

    /// The repo the test works in, as bottle keys it.
    pub fn key(&self) -> String {
        Repo::of(&self.repo).key()
    }

    /// A thread's directory in bottle's home.
    pub fn thread_dir(&self, thread: &str) -> PathBuf {
        self.home.join(self.key()).join(thread)
    }

    /// Another repo, `tool`, that `thread` has from its next bottle on, at /workspace/tool: its alone, by
    /// its record, where `bottle configure --git` is every thread's.
    pub fn give_another_repo(&self, thread: &str) -> PathBuf {
        let tool = self.tmp.join("tool");
        let path = tool.to_str().unwrap();
        self.git(&["init", "-q", "-b", "main", path]);
        std::fs::write(tool.join("tool.txt"), "v1\n").unwrap();
        self.git(&["-C", path, "add", "."]);
        self.git(&["-C", path, "commit", "-q", "-m", "a tool"]);
        let record = current_slot(&self.thread_dir(thread))
            .expect("a thread record")
            .join("thread.json");
        let mut told = read_json(&record).unwrap();
        told["repos"] =
            json!([{"path": "/workspace/tool", "repo": tool, "notes": "/repo-notes/tool"}]);
        write_json(&record, &told);
        tool
    }

    /// A thread's record.
    pub fn thread(&self, thread: &str) -> Value {
        let slot = current_slot(&self.thread_dir(thread)).expect("a thread record");
        read_json(&slot.join("thread.json")).unwrap()
    }

    /// A thread's bottle's record.
    pub fn record(&self, thread: &str) -> Value {
        let key = self.key();
        read_json(
            &self
                .thread_dir(thread)
                .join("bottles")
                .join(format!("{key}-{thread}.json")),
        )
        .unwrap()
    }

    pub fn bottle_name(&self, thread: &str) -> String {
        format!("{}-{thread}", self.key())
    }

    /// The stand-in bottle-runner's state, here.
    pub fn cli(&self) -> Value {
        read_json(&self.cli_state).unwrap_or_else(
            || json!({"machines": {}, "disks": [], "calls": [], "execs": [], "builds": [], "pulls": []}),
        )
    }

    /// The images here, oldest first (see images_in).
    pub fn images(&self) -> Vec<Value> {
        images_in(&self.cli())
    }

    pub fn set_cli(&self, state: &Value) {
        write_json(&self.cli_state, state);
    }

    /// A thread's machine, here.
    pub fn machine(&self, thread: &str) -> Value {
        self.cli()["machines"][self.bottle_name(thread)].clone()
    }

    /// Change a thread's machine, here, as if bottle-runner had.
    pub fn set_machine(&self, thread: &str, fields: Value) {
        let mut state = self.cli();
        let machine = &mut state["machines"][self.bottle_name(thread)];
        for (k, v) in fields.as_object().unwrap() {
            machine[k] = v.clone();
        }
        self.set_cli(&state);
    }

    /// What ran in a thread's machine, here, in order.
    pub fn execs(&self, thread: &str) -> Vec<Value> {
        let bottle = self.bottle_name(thread);
        self.cli()["execs"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["machine"] == bottle.as_str())
            .cloned()
            .collect()
    }

    /// The setup steps that ran in a thread's machine, in order.
    pub fn steps(&self, thread: &str) -> Vec<String> {
        self.execs(thread)
            .iter()
            .filter_map(|e| {
                e["step"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(String::from)
            })
            .collect()
    }

    /// bottle-runner's calls here of `command`, each its arguments.
    pub fn calls(&self, command: &str) -> Vec<Vec<String>> {
        self.cli()["calls"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c[0] == command)
            .map(|c| {
                c.as_array()
                    .unwrap()
                    .iter()
                    .map(|a| a.as_str().unwrap().to_string())
                    .collect()
            })
            .collect()
    }

    /// A thread's machine's directory: where what runs in it runs.
    pub fn there(&self, thread: &str) -> PathBuf {
        self.cli_state
            .parent()
            .unwrap()
            .join("machines")
            .join(self.bottle_name(thread))
    }

    /// A thread's machine's workspace.
    pub fn workspace(&self, thread: &str) -> PathBuf {
        self.there(thread).join("workspace/project")
    }

    /// A table `bottle` prints without a terminal, the one whose header starts with `first`
    /// ("THREAD", "ARCHIVED"): each row's cells by their header's name, in order. Empty if
    /// there's no such table.
    pub fn table(&self, first: &str) -> Vec<std::collections::BTreeMap<String, String>> {
        let out = self.ok(&[]);
        let mut lines = out
            .lines()
            .skip_while(|l| l.split('\t').next() != Some(first));
        let Some(header) = lines.next() else {
            return Vec::new();
        };
        let header: Vec<&str> = header.split('\t').collect();
        lines
            .map(|l| l.split('\t').collect::<Vec<_>>())
            .take_while(|cells| cells.len() == header.len())
            .map(|cells| {
                header
                    .iter()
                    .zip(cells)
                    .map(|(h, c)| (h.to_string(), c.to_string()))
                    .collect()
            })
            .collect()
    }

    /// The repo's threads, in the TUI's order: most recently active first.
    pub fn threads(&self) -> Vec<String> {
        self.table("THREAD")
            .into_iter()
            .map(|r| r["THREAD"].clone())
            .collect()
    }

    /// The threads' table's rows, by thread: the words of its STATE, RUNNER, SIDECAR, SNAPSHOT
    /// (its age, then its size, under a blank header), then ACTIVE.
    pub fn rows(&self) -> std::collections::BTreeMap<String, Vec<String>> {
        self.table("THREAD")
            .into_iter()
            .map(|r| {
                let row = ["STATE", "RUNNER", "SIDECAR", "SNAPSHOT", "", "ACTIVE"]
                    .iter()
                    .flat_map(|h| {
                        r[*h]
                            .split_whitespace()
                            .map(String::from)
                            .collect::<Vec<_>>()
                    })
                    .collect();
                (r["THREAD"].clone(), row)
            })
            .collect()
    }

    /// A runner added, `name`: ssh to it the stand-in, running "there" here, in a home of its own,
    /// and the bottle-runner bottle copies there the stand-in, with a state of its own.
    pub fn add_runner(&mut self, name: &str) -> Runner {
        let short = self.tmp.join("runner");
        if !short.exists() {
            fs::create_dir_all(short.join("remotes")).unwrap();
            std::os::unix::fs::symlink(standin(), short.join("ssh")).unwrap();
            fs::write(short.join("kvm"), "").unwrap();
            // The stand-in runner's, as Linux names it: a Mac's arm64 is aarch64.
            let arch = String::from_utf8(Command::new("uname").arg("-m").output().unwrap().stdout)
                .unwrap()
                .trim()
                .replace("arm64", "aarch64");
            let dist = short
                .join("dists")
                .join(format!("dist-{arch}-unknown-linux-musl"));
            fs::create_dir_all(&dist).unwrap();
            // Each runner's own state: its home is $HOME there.
            fs::create_dir_all(short.join("bin")).unwrap();
            std::os::unix::fs::symlink(standin(), short.join("bin").join("bottle-runner")).unwrap();
            fs::write(
                dist.join("bottle-runner"),
                format!(
                    "#!/bin/sh\nFAKE_CLI_STATE=\"$HOME/.standin/state.json\" exec {} \"$@\"\n",
                    short.join("bin").join("bottle-runner").display()
                ),
            )
            .unwrap();
            Command::new("chmod")
                .arg("+x")
                .arg(dist.join("bottle-runner"))
                .status()
                .unwrap();
            manifest(&dist);
            let s = |p: PathBuf| p.display().to_string();
            for (k, v) in [
                ("BOTTLE_SSH", s(short.join("ssh"))),
                ("BOTTLE_RUNNER_DISTS", s(short.join("dists"))),
                ("FAKE_SSH_LOG", s(short.join("ssh.log"))),
                ("FAKE_REMOTES", s(short.join("remotes"))),
                ("FAKE_KVM", s(short.join("kvm"))),
                ("FAKE_SSH_OFF", s(short.join("off"))),
            ] {
                self.set(k, v);
            }
        }
        self.ok(&["runner", "add", name, "--ssh", name]);
        Runner {
            home: short.join("remotes").join(name),
            off: short.join("off"),
            key: self.key(),
        }
    }
}

impl Drop for Bottle {
    fn drop(&mut self) {
        let _ = self
            .command(&["serve", "stop"], None, &[])
            .stdin(Stdio::null())
            .output();
        let _ = fs::remove_dir_all(&self.tmp);
    }
}

/// The images in a stand-in bottle-runner's `state`, oldest first: each disk bottle built, as its
/// name says what it's for ("base-with-tools", the words before its random ones), its name, the disks
/// it is and is on (bottom first), its labels, and the environment it gives. Not those that were
/// pulled.
pub fn images_in(state: &Value) -> Vec<Value> {
    let disks = state["disks"].as_array().unwrap();
    let chain = |top: &Value| {
        let mut chain = vec![top["name"].clone()];
        let mut at = top["parent"].clone();
        while let Some(below) = disks.iter().find(|d| d["name"] == at) {
            chain.insert(0, below["name"].clone());
            at = below["parent"].clone();
        }
        chain
    };
    disks
        .iter()
        .filter(|d| d["labels"].get("bottle.inputs").is_some())
        .filter(|d| d["labels"].get("oci.env").is_none())
        .map(|d| {
            let name = d["name"].as_str().unwrap();
            let tag = name.rsplit_once('-').unwrap().0;
            let env: Value =
                serde_json::from_str(d["labels"]["bottle.env"].as_str().unwrap()).unwrap();
            json!({"tag": tag, "name": name, "disks": chain(d), "labels": d["labels"], "env": env})
        })
        .collect()
}

/// A runner added by a test: its home there, and the file whose presence turns every runner off.
pub struct Runner {
    pub home: PathBuf,
    pub off: PathBuf,
    key: String,
}

impl Runner {
    pub fn state_path(&self) -> PathBuf {
        self.home.join(".standin").join("state.json")
    }

    /// Its stand-in bottle-runner's state.
    pub fn cli(&self) -> Value {
        read_json(&self.state_path()).unwrap_or_else(
            || json!({"machines": {}, "disks": [], "calls": [], "execs": [], "builds": [], "pulls": []}),
        )
    }

    pub fn machine(&self, thread: &str) -> Value {
        self.cli()["machines"][format!("{}-{thread}", self.key)].clone()
    }

    pub fn set_machine(&self, thread: &str, fields: Value) {
        let mut state = self.cli();
        let machine = &mut state["machines"][format!("{}-{thread}", self.key)];
        for (k, v) in fields.as_object().unwrap() {
            machine[k] = v.clone();
        }
        write_json(&self.state_path(), &state);
    }

    /// A thread's machine's workspace there.
    pub fn workspace(&self, thread: &str) -> PathBuf {
        self.state_path()
            .parent()
            .unwrap()
            .join("machines")
            .join(format!("{}-{thread}", self.key))
            .join("workspace/project")
    }

    /// Turned off, or on again.
    pub fn power(&self, on: bool) {
        if on {
            let _ = fs::remove_file(&self.off);
        } else {
            fs::write(&self.off, "").unwrap();
        }
    }
}

/// A distribution's manifest, as xtask writes it: each file's sha256 and name, as sha256sum writes
/// them.
pub fn manifest(dist: &Path) {
    let mut names: Vec<String> = fs::read_dir(dist)
        .unwrap()
        .flatten()
        .filter(|e| e.path().is_file())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !n.starts_with('.'))
        .collect();
    names.sort();
    let lines: String = names
        .iter()
        .map(|n| {
            let digest = Sha256::digest(fs::read(dist.join(n)).unwrap());
            let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
            format!("{hex}  {n}\n")
        })
        .collect();
    fs::write(dist.join(".files"), lines).unwrap();
}

/// Wait until `done`, for as long as 20 seconds.
pub fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// What each session runs, and the script that attaches to one (threads.rs).
const REFRESH: &str = r#"for notes in /repo-notes/project /global-notes; do [ "$(git -C $notes symbolic-ref -q --short HEAD 2>/dev/null)" != main ] || git -C $notes pull -q --ff-only host main >/dev/null 2>&1; done
"#;
const CLAUDE_SESSION: &str = include_str!("../../features/claude/session.sh");
pub const SHELL_SESSION: &str = "exec bash -l";
pub const ATTACH: &str = r#"attach() {
  for i in $(seq 20); do [ "$(stty size)" = "0 0" ] || { shpool attach -f "$1"; return; }; sleep 0.1; done
  echo "bottle: the terminal has no size, so it wasn't attached" >&2; exit 1
}
started=$(date +%s)
attach "$1" && exit 0
status=$?
[ $(($(date +%s) - started)) -le 1 ] || exit $status
echo "bottle: shpool couldn't show the $1 session any more, so it's been started again" >&2
shpool kill "$1"
env TERM=xterm-256color BOTTLE_SESSION="$4" shpool attach --background --dir "$3" --cmd "$2" "$1" || exit $status
attach "$1"
"#;

pub fn session(name: &str) -> String {
    match name {
        "claude" => format!("{REFRESH}{CLAUDE_SESSION}"),
        "shell" => SHELL_SESSION.into(),
        _ => panic!("no session {name}"),
    }
}

/// `s`, quoted for sh as Python's shlex.quote has it.
pub fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "@%+=:,./-_".contains(c))
    {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

/// What a session runs, as shpool's --cmd takes it: its script from its environment, and its arguments.
pub fn session_command(name: &str) -> String {
    let run = r#"script=$BOTTLE_SESSION; unset BOTTLE_SESSION; eval "$script""#;
    let mut words = vec!["sh", "-c", run, name];
    if name == "claude" {
        words.extend([
            "repo=/repo-notes/project/rules",
            "global=/global-notes/rules",
            "--",
            "/workspace/project",
            "/notes",
            "/repo-notes/project",
            "/global-notes",
        ]);
    }
    words
        .iter()
        .map(|w| shell_quote(w))
        .collect::<Vec<_>>()
        .join(" ")
}

/// What attaches to session `name` of a thread of the repo's.
pub fn attach_argv(name: &str) -> Vec<String> {
    argv(&[
        "sh",
        "-c",
        ATTACH,
        "attach",
        name,
        &session_command(name),
        "/workspace/project",
        &session(name),
    ])
}

impl Bottle {
    /// The repo's directory in bottle's home.
    pub fn repo_dir(&self) -> PathBuf {
        self.home.join(self.key())
    }

    /// The repo's spec, as bottle reads it: every one has the features bottle needs. None if it has
    /// none saved.
    pub fn repo_spec(&self) -> Option<Value> {
        let mut spec = read_json(&self.repo_dir().join("spec.json"))?;
        let mut features: Vec<Value> = spec["features"].as_array().cloned().unwrap_or_default();
        if !features
            .iter()
            .any(|f| f.as_str().unwrap().split(':').next() == Some("tools"))
        {
            features.push(json!("tools"));
        }
        spec["features"] = json!(features);
        Some(spec)
    }

    pub fn save_spec(&self, spec: &Value) {
        let dir = self.repo_dir();
        if !dir.join("repo.json").exists() {
            let repo = Repo::of(&self.repo);
            write_json(
                &dir.join("repo.json"),
                &json!({"name": repo.name, "path": repo.path}),
            );
        }
        write_json(&dir.join("spec.json"), spec);
    }

    /// The argv of each command that ran in a thread's machine, here.
    pub fn ran(&self, thread: &str) -> Vec<Vec<String>> {
        self.execs(thread)
            .iter()
            .map(|e| {
                e["argv"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|a| a.as_str().unwrap().to_string())
                    .collect()
            })
            .collect()
    }
}

/// `words`, as owned strings, for comparing with what ran.
pub fn argv(words: &[&str]) -> Vec<String> {
    words.iter().map(|w| w.to_string()).collect()
}

/// What a snapshot is (snapshots.rs): its files.
pub const WORKSPACE_ARCHIVE: &str = "workspace-project.tar.gz";
pub const NOTES_ARCHIVE: &str = "notes.tar.gz";
pub const REPO_NOTES_ARCHIVE: &str = "repo-notes-project.tar.gz";
pub const GLOBAL_NOTES_ARCHIVE: &str = "global-notes.tar.gz";
pub const CLAUDE_ARCHIVE: &str = "claude.tar.gz";
pub const WORK: &str = "work.txt";
/// Written as it's taken.
pub const TAKEN: &str = "taken";
/// A snapshot's of a bottle with the claude feature.
pub const SNAPSHOT: [&str; 7] = [
    WORKSPACE_ARCHIVE,
    NOTES_ARCHIVE,
    REPO_NOTES_ARCHIVE,
    GLOBAL_NOTES_ARCHIVE,
    CLAUDE_ARCHIVE,
    WORK,
    TAKEN,
];

/// The start of the script that writes a workspace's archive for a pause, every file kept
/// (snapshots.rs).
pub fn workspace_out(workspace: &str) -> String {
    format!("p={workspace}\nm=\nt=$(mktemp -d)")
}

impl Bottle {
    /// A bottle's record, kept with its thread's.
    pub fn bottle_record(&self, thread: &str, bottle: &str) -> Value {
        read_json(
            &self
                .thread_dir(thread)
                .join("bottles")
                .join(format!("{bottle}.json")),
        )
        .unwrap()
    }
}

impl Runner {
    /// Its stand-in bottle-runner's calls of `command`, each its arguments.
    pub fn calls(&self, command: &str) -> Vec<Vec<String>> {
        self.cli()["calls"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c[0] == command)
            .map(|c| {
                c.as_array()
                    .unwrap()
                    .iter()
                    .map(|a| a.as_str().unwrap().to_string())
                    .collect()
            })
            .collect()
    }

    /// The argv of each command that ran in machine `name` there.
    pub fn ran(&self, name: &str) -> Vec<Vec<String>> {
        self.cli()["execs"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["machine"] == name)
            .map(|e| {
                e["argv"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|a| a.as_str().unwrap().to_string())
                    .collect()
            })
            .collect()
    }

    /// Machine `name` there, whatever its thread.
    pub fn machine_named(&self, name: &str) -> Value {
        self.cli()["machines"][name].clone()
    }

    pub fn set_machine_named(&self, name: &str, fields: Value) {
        let mut state = self.cli();
        for (k, v) in fields.as_object().unwrap() {
            state["machines"][name][k] = v.clone();
        }
        write_json(&self.state_path(), &state);
    }
}

impl Bottle {
    /// Machine `name`'s directory, here: where what runs in it runs.
    pub fn machine_dir(&self, name: &str) -> PathBuf {
        self.cli_state.parent().unwrap().join("machines").join(name)
    }

    /// The argv of each command that ran in machine `name`, here.
    pub fn ran_in(&self, name: &str) -> Vec<Vec<String>> {
        self.cli()["execs"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["machine"] == name)
            .map(|e| {
                e["argv"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|a| a.as_str().unwrap().to_string())
                    .collect()
            })
            .collect()
    }
}

/// A TCP server on 127.0.0.1 standing in for a bottle's machine: each connection carried to bottle
/// serve's socket at `socket` as bottle-runner carries one the machine routes there, after a PROXY
/// header saying it was to git.bottle.internal (at 192.0.2.1:80) from `machine`. Its port.
pub fn bridge(socket: PathBuf, machine: String) -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for client in listener.incoming().flatten() {
            let (socket, machine) = (socket.clone(), machine.clone());
            std::thread::spawn(move || carry(client, &socket, &machine));
        }
    });
    port
}

fn carry(client: std::net::TcpStream, socket: &Path, machine: &str) {
    let Ok(mut there) = std::os::unix::net::UnixStream::connect(socket) else {
        return;
    };
    if there.write_all(&proxy_header(machine)).is_err() {
        return;
    }
    let (mut from_client, mut to_client) = (client.try_clone().unwrap(), client);
    let (mut from_there, mut to_there) = (there.try_clone().unwrap(), there);
    let up = std::thread::spawn(move || {
        let _ = std::io::copy(&mut from_client, &mut to_there);
        let _ = to_there.shutdown(std::net::Shutdown::Write);
    });
    let _ = std::io::copy(&mut from_there, &mut to_client);
    let _ = to_client.shutdown(std::net::Shutdown::Write);
    let _ = up.join();
}

/// A PROXY protocol v2 header, as bottle-runner writes one: to git.bottle.internal, from `machine`.
pub fn proxy_header(machine: &str) -> Vec<u8> {
    header(
        [192, 0, 2, 1],
        80,
        Some("git.bottle.internal"),
        false,
        machine,
    )
}

/// The bottle-runner the tests with real VMs run: this checkout's distribution, as `cargo xtask test
/// --vm` built it. None, said why, without --vm: they boot VMs, and the first build takes minutes.
pub fn real_bottle_runner() -> Option<PathBuf> {
    if std::env::var_os("XTASK_VM_BOTTLE_RUNNER").is_none() {
        eprintln!("skipped: boots VMs; run with `cargo xtask test --vm`");
        return None;
    }
    Some(given("XTASK_VM_BOTTLE_RUNNER"))
}

/// The screen `out` leaves, as on_terminal's 24 by 80 terminal shows it: a row each. ratatui
/// redraws only the cells that changed, so a text already partly on screen is written in pieces,
/// and only the screen has it whole. Moves (CSI row;col H), clears (CSI 2J, CSI K) and text are
/// followed, and the rest (colours, modes) left out.
pub fn screen(out: &str) -> Vec<String> {
    const ROWS: usize = 24;
    const COLS: usize = 80;
    let mut grid = vec![vec![' '; COLS]; ROWS];
    let (mut row, mut col) = (0usize, 0usize);
    let mut chars = out.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => {
                if chars.peek() != Some(&'[') {
                    chars.next();
                    continue;
                }
                chars.next();
                let mut params = String::new();
                let mut command = ' ';
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        command = c;
                        break;
                    }
                    params.push(c);
                }
                let numbers: Vec<usize> = params
                    .trim_start_matches('?')
                    .split(';')
                    .map(|n| n.parse().unwrap_or(0))
                    .collect();
                let at = |i: usize| numbers.get(i).copied().filter(|&n| n > 0).unwrap_or(1);
                match command {
                    'H' | 'f' => (row, col) = (at(0) - 1, at(1) - 1),
                    'J' if numbers.first() == Some(&2) => {
                        grid = vec![vec![' '; COLS]; ROWS];
                    }
                    'K' if row < ROWS => {
                        for cell in grid[row].iter_mut().skip(col) {
                            *cell = ' ';
                        }
                    }
                    _ => {}
                }
            }
            '\r' => col = 0,
            '\n' => row += 1,
            c if c.is_control() => {}
            c => {
                if row < ROWS && col < COLS {
                    grid[row][col] = c;
                }
                col += 1;
            }
        }
    }
    grid.into_iter()
        .map(|r| r.into_iter().collect::<String>().trim_end().to_string())
        .collect()
}

/// A terminal of `rows` by `cols`, as a person would run bottle in: its master side, for the test,
/// and the side the command gets.
pub fn terminal(rows: u16, cols: u16) -> (OwnedFd, OwnedFd) {
    use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
    let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
    grantpt(&master).unwrap();
    unlockpt(&master).unwrap();
    let name = ptsname(&master, Vec::new()).unwrap();
    let slave = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOCTTY)
        .open(std::ffi::OsStr::from_bytes(name.as_bytes()))
        .unwrap();
    resize(&master, rows, cols);
    (master, slave.into())
}

/// The terminal `master` is the master side of made `rows` by `cols`.
pub fn resize(master: impl AsFd, rows: u16, cols: u16) {
    let size = rustix::termios::Winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    rustix::termios::tcsetwinsize(master, size).unwrap();
}

/// `command` started in a session of its own, whose controlling terminal is the one on its stdin.
pub fn in_terminal(command: &mut Command) {
    // SAFETY: setsid and TIOCSCTTY between fork and exec, system calls with no allocation.
    unsafe {
        command.pre_exec(|| {
            rustix::process::setsid()?;
            rustix::process::ioctl_tiocsctty(rustix::stdio::stdin())?;
            Ok(())
        });
    }
}

/// Whether `fd` has something to read (or has ended) within `ms` milliseconds.
pub fn readable(fd: impl AsFd, ms: u32) -> bool {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    let timeout = Timespec {
        tv_sec: i64::from(ms / 1000),
        tv_nsec: i64::from(ms % 1000) * 1_000_000,
    };
    poll(&mut [PollFd::new(&fd, PollFlags::IN)], Some(&timeout)).is_ok_and(|n| n > 0)
}

/// `signal` sent to the process group `group` leads.
pub fn signal_group(group: u32, signal: rustix::process::Signal) {
    let group = rustix::process::Pid::from_raw(group as i32).unwrap();
    rustix::process::kill_process_group(group, signal).unwrap();
}
