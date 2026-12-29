//! What bottle relies on bottle-runner for (machines.rs says), against a real bottle-runner: only
//! with `cargo xtask test --vm` (harness::real_bottle_runner). Checks it as
//! bottle drives it, word for word, with a stand-in for bottle serve's services socket, on one alpine
//! machine made for the test and deleted after, its BOTTLE_VM_HOME a temporary directory. Run it
//! after changing bottle-runner, the agent or libkrun.
//!
//! One test, its checks in order: they share the machine, which is deleted however it ends.

mod harness;

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};

use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bottle_formats::image::{Build, Context, Network, Step};
use bottle_formats::listing::Disk;
use bottle_formats::pack::pack;
use bottle_formats::policy::Policy;
use serde_json::{Value, json};

/// Where a bottle reaches bottle serve's git service, as bottle's policy routes it: by name.
const HOST: &str = "git.bottle.internal";
const HOST_ADDRESS: &str = "192.0.2.1";
/// Where a build's directory is in its VM.
const MOUNT: &str = "/run/bottle-build";
const STANDIN: &str = "the-egress-proxy-holds-the-real-one";
/// An address the machine's policy refuses (private, no name allowed there), to see what a refused
/// flow does.
const DENIED: &str = "192.0.2.99";

/// A connection the stand-in services socket took: where to, the name and machine its PROXY header
/// said, and its first line.
#[derive(Debug, Clone)]
struct Flow {
    address: String,
    port: u16,
    name: Option<String>,
    machine: Option<String>,
    first: Vec<u8>,
}

/// bottle serve's services socket, as little as bottle-runner needs: what the machine's policy routes
/// here is answered as bottle serve answers git, and each connection recorded.
fn stand_in(path: &Path) -> Arc<Mutex<Vec<Flow>>> {
    let flows = Arc::new(Mutex::new(Vec::new()));
    let listener = UnixListener::bind(path).unwrap();
    let recorded = flows.clone();
    std::thread::spawn(move || {
        for connection in listener.incoming().flatten() {
            let recorded = recorded.clone();
            std::thread::spawn(move || {
                let mut stream = BufReader::new(connection);
                let mut fixed = [0u8; 16];
                if stream.read_exact(&mut fixed).is_err()
                    || &fixed[..12] != b"\r\n\r\n\x00\r\nQUIT\n"
                {
                    return;
                }
                let mut body = vec![0u8; u16::from_be_bytes([fixed[14], fixed[15]]) as usize];
                stream.read_exact(&mut body).unwrap();
                let address = format!("{}.{}.{}.{}", body[4], body[5], body[6], body[7]);
                let port = u16::from_be_bytes([body[10], body[11]]);
                let (mut name, mut machine, mut at) = (None, None, 12);
                while at + 3 <= body.len() {
                    let length = u16::from_be_bytes([body[at + 1], body[at + 2]]) as usize;
                    let value =
                        String::from_utf8_lossy(&body[at + 3..at + 3 + length]).into_owned();
                    match body[at] {
                        0x02 => name = Some(value),
                        0xE0 => machine = Some(value),
                        _ => {}
                    }
                    at += 3 + length;
                }
                let mut first = Vec::new();
                let _ = stream.read_until(b'\n', &mut first);
                recorded.lock().unwrap().push(Flow {
                    address,
                    port,
                    name,
                    machine,
                    first,
                });
                let body = b"answered by the service\n";
                let mut out = stream.into_inner();
                let _ = out.write_all(
                    &[
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        )
                        .as_bytes(),
                        body,
                    ]
                    .concat(),
                );
            });
        }
    });
    flows
}

/// The contract's machine, and what it's checked with; deleted, and its home with it, when dropped.
struct Contract {
    cli: PathBuf,
    work: PathBuf,
    home: PathBuf,
    machine: String,
    flows: Arc<Mutex<Vec<Flow>>>,
}

impl Contract {
    /// bottle-runner with `args`, its stdout; its own message, if it fails.
    /// bottle-runner's `args`, a machine's command under `vm`, as bottle runs them.
    fn run(&self, args: &[&str], input: &str) -> Result<String, String> {
        let machine = !matches!(args.first(), Some(&("disk" | "build" | "oci" | "vm")));
        let mut child = Command::new(&self.cli)
            .args(machine.then_some("vm"))
            .args(args)
            .env("BOTTLE_VM_HOME", &self.home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        if !out.status.success() {
            let said = String::from_utf8_lossy(&out.stderr);
            return Err(said
                .trim()
                .lines()
                .last()
                .unwrap_or_default()
                .trim_start_matches("bottle-runner: ")
                .to_string());
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    fn ok(&self, args: &[&str]) -> String {
        self.run(args, "")
            .unwrap_or_else(|e| panic!("bottle-runner {args:?}: {e}"))
    }

    /// A machine's policy, as bottle makes one: git by its name, and ssh to bottles, routed to the stand-in,
    /// nothing cached.
    fn network(&self) -> Policy {
        let socket = self.work.join("services.sock");
        let policy = json!({"allow_private": [], "cache": [], "routes": [
            {"host": HOST, "port": 80, "socket": socket},
            {"network": "192.0.2.0/24", "port": 22, "socket": socket},
        ]});
        serde_json::from_value(policy).unwrap()
    }

    /// Disk `name`, made on `parent` by `build`, what its steps say on stderr. Its stdin is open
    /// till it's done, as bottle has it.
    fn build(&self, name: &str, parent: &str, build: &Build, tar: &[u8]) -> Disk {
        let mut child = Command::new(&self.cli)
            .args(["build", name, "--parent", parent, "--size", "64"])
            .env("BOTTLE_VM_HOME", &self.home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        build.write(tar, &mut stdin).unwrap();
        let mut disk = String::new();
        let mut stdout = child.stdout.take().unwrap();
        stdout.read_to_string(&mut disk).unwrap();
        drop(stdin);
        assert!(child.wait().unwrap().success());
        serde_json::from_str(&disk).unwrap()
    }

    /// A machine on `image` (its top disk), as bottle makes one: its root a disk of its own on that,
    /// with the image's environment (`oci.env`, where it was pulled) under `env`. Disks `disks` too,
    /// each at its path.
    fn create(
        &self,
        name: &str,
        image: &str,
        mounts: &[(&Path, &str)],
        env: &[(&str, &str)],
        cpus: u64,
        disks: &[(&str, &str)],
    ) {
        self.ok(&["disk", "create", name, "--size", "64", "--parent", image]);
        let mut args = vec!["create".to_string(), name.into()];
        args.extend(["--disk".into(), format!("{name}:/")]);
        for (disk, path) in disks {
            args.extend(["--disk".into(), format!("{disk}:{path}")]);
        }
        args.extend(["--cpus".into(), cpus.to_string()]);
        for (source, target) in mounts {
            args.extend(["-v".into(), format!("{}:{target}:ro", source.display())]);
        }
        let mut all = self.env_of(image);
        all.extend(env.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        for (key, value) in all {
            args.extend(["-e".into(), format!("{key}={value}")]);
        }
        args.extend(["--network".into(), "-".into()]);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let network = serde_json::to_string(&self.network()).unwrap();
        self.run(&args, &network)
            .unwrap_or_else(|e| panic!("bottle-runner {args:?}: {e}"));
    }

    /// The environment of a machine on `image`: the pulled disk's under it, as its label has it.
    fn env_of(&self, image: &str) -> BTreeMap<String, String> {
        let disks: Vec<Disk> = serde_json::from_str(&self.ok(&["disk", "ls", "--json"])).unwrap();
        let mut at = Some(image.to_string());
        while let Some(disk) = at.and_then(|n| disks.iter().find(|d| d.name == n)) {
            if let Some(env) = disk.labels.get("oci.env") {
                return serde_json::from_str(env).unwrap();
            }
            at = disk.parent.clone();
        }
        BTreeMap::new()
    }

    /// `reference` pulled onto disk `name`.
    fn pull(&self, reference: &str, name: &str) {
        self.ok(&["oci", "pull", reference, name, "--size", "64"]);
    }

    fn state(&self, name: &str) -> Option<String> {
        match self.run(&["status", name, "--json"], "") {
            Ok(out) => Some(
                serde_json::from_str::<Value>(&out).unwrap()["state"]
                    .as_str()
                    .unwrap()
                    .to_string(),
            ),
            Err(e) if e.starts_with("no machine ") => None,
            Err(e) => panic!("status {name}: {e}"),
        }
    }

    /// Deletes machine `name`, and its root, as bottle does.
    fn delete(&self, name: &str) {
        if self.state(name).is_some() {
            let _ = self.run(&["delete", name, "-f"], "");
        }
        let _ = self.run(&["disk", "rm", name], "");
    }

    fn exec_args(
        name: &str,
        argv: &[&str],
        user: Option<&str>,
        workdir: Option<&str>,
        env: &[(&str, &str)],
        tty: bool,
    ) -> Vec<String> {
        let mut args = vec!["vm".to_string(), "exec".to_string(), name.into()];
        if tty {
            args.push("-t".into());
        }
        if let Some(user) = user {
            args.extend(["-u".into(), user.into()]);
        }
        if let Some(workdir) = workdir {
            args.extend(["-w".into(), workdir.into()]);
        }
        for (key, value) in env {
            args.extend(["-e".into(), format!("{key}={value}")]);
        }
        args.push("--".into());
        args.extend(argv.iter().map(|a| a.to_string()));
        args
    }

    fn exec(
        &self,
        name: &str,
        argv: &[&str],
        user: Option<&str>,
        workdir: Option<&str>,
        env: &[(&str, &str)],
    ) -> Result<String, String> {
        let args = Contract::exec_args(name, argv, user, workdir, env, false);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        self.run(&args, "")
    }

    /// `argv` in the machine, as bottle-runner runs a command for a caller (bottle-runner exec), bytes in and out.
    fn bytes(&self, argv: &[&str], input: &[u8]) -> Output {
        let args = Contract::exec_args(&self.machine, argv, None, None, &[], false);
        let mut child = Command::new(&self.cli)
            .args(&args)
            .env("BOTTLE_VM_HOME", &self.home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let input = input.to_vec();
        let writer = std::thread::spawn(move || {
            let _ = stdin.write_all(&input);
        });
        let out = child.wait_with_output().unwrap();
        writer.join().unwrap();
        out
    }

    /// `argv` in the machine with a terminal of `rows` x `columns`, `react` shown what it's written
    /// so far, and the terminal, each time it writes more; till it ends. What it wrote, and how it
    /// ended (-1: it hadn't, after a minute, and was killed).
    fn on_terminal(
        &self,
        argv: &[&str],
        rows: u16,
        columns: u16,
        react: impl Fn(&[u8], &fs::File),
    ) -> (Vec<u8>, i32) {
        let (master, slave) = harness::terminal(rows, columns);
        let args = Contract::exec_args(&self.machine, argv, None, None, &[], true);
        let mut command = Command::new(&self.cli);
        command
            .args(&args)
            .env("BOTTLE_VM_HOME", &self.home)
            .stdin(Stdio::from(slave.try_clone().unwrap()))
            .stdout(Stdio::from(slave.try_clone().unwrap()))
            .stderr(Stdio::from(slave.try_clone().unwrap()));
        harness::in_terminal(&mut command);
        let mut child = command.spawn().unwrap();
        // Both have the terminal open, and on Linux it ends only once nothing here does.
        drop((command, slave));
        let mut terminal = fs::File::from(master);
        let mut out = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(60);
        while Instant::now() < deadline {
            if harness::readable(&terminal, 1000) {
                let mut chunk = [0u8; 1024];
                match terminal.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => out.extend_from_slice(&chunk[..n]),
                }
            }
            react(&out, &terminal);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return (out, -1);
        }
        (out, child.wait().unwrap().code().unwrap_or(-1))
    }
}

impl Drop for Contract {
    fn drop(&mut self) {
        self.delete(&format!("{}-built", self.machine));
        self.delete(&format!("{}-mounted", self.machine));
        self.delete(&self.machine);
        let _ = fs::remove_dir_all(&self.work);
    }
}

fn has(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

#[test]
fn bottle_runner_does_what_bottle_relies_on() {
    let Some(cli) = harness::real_bottle_runner() else {
        return;
    };
    let work = std::env::temp_dir().join(format!("krun-contract-{}", std::process::id()));
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(work.join("ro")).unwrap();
    fs::write(work.join("ro/file"), "from the host\n").unwrap();
    let flows = stand_in(&work.join("services.sock"));
    let unique: String = format!(
        "{:08x}",
        std::process::id() ^ Instant::now().elapsed().subsec_nanos()
    );
    let c = Contract {
        cli,
        home: work.join("home"),
        work: work.clone(),
        machine: format!("contract-{unique}"),
        flows,
    };
    let alpine = format!("{}-alpine", c.machine);
    c.pull("alpine", &alpine);
    c.create(
        &c.machine,
        &alpine,
        &[(&work.join("ro"), "/mnt/ro")],
        &[("STANDIN", STANDIN)],
        2,
        &[],
    );
    c.ok(&["start", &c.machine]);
    c.exec(
        &c.machine,
        &[
            "sh",
            "-c",
            &format!("echo '{HOST_ADDRESS} {HOST}' >> /etc/hosts"),
        ],
        Some("root"),
        None,
        &[],
    )
    .unwrap();

    a_built_disk_boots(&c, &alpine);
    decided_egress(&c);
    exec(&c);
    bytes(&c);
    an_unread_stream_holds_up_nothing_else(&c);
    tty(&c);
    a_read_only_mount(&c);
    stop_and_start_keep_the_disk(&c);
    a_mounted_disk(&c, &alpine);
}

/// bottle has bottle-runner build disks (builds.rs): steps on a registry's image, pulled, in a
/// directory they're given, connections decided, each with the environment bottle gives it. Then a
/// machine boots on the disk it made.
fn a_built_disk_boots(c: &Contract, alpine: &str) {
    let context = c.work.join("probe");
    fs::create_dir_all(&context).unwrap();
    fs::write(
        context.join("install.sh"),
        "#!/bin/sh\nset -e\nwget -q -T 10 -O /dev/null https://example.com\ncat message > /hello\n",
    )
    .unwrap();
    fs::write(context.join("message"), "built by bottle-runner\n").unwrap();
    let mut env = c.env_of(alpine);
    env.insert("PROBE".into(), "given by bottle".into());
    let steps = vec![
        Step::Run {
            run: vec!["/bin/sh".into(), "./install.sh".into()],
            env: env.clone(),
            cwd: Some(MOUNT.into()),
        },
        Step::Label {
            label: "probe".into(),
            run: vec!["sh".into(), "-c".into(), "echo $PROBE; cat /hello".into()],
            env,
        },
    ];
    let tar = pack(&context).unwrap();
    let build = Build {
        steps,
        context: Some(Context {
            target: MOUNT.into(),
            bytes: tar.len() as u64,
        }),
        network: Network::Policy(serde_json::from_str(r#"{"cache": []}"#).unwrap()),
    };
    let probe = format!("{}-probe", c.machine);
    let built = c.build(&probe, alpine, &build, &tar);
    assert_eq!(built.parent.as_deref(), Some(alpine));
    assert_eq!(
        built.labels["probe"],
        "given by bottle\nbuilt by bottle-runner"
    );
    let name = format!("{}-built", c.machine);
    c.create(&name, &probe, &[], &[], 1, &[]);
    c.ok(&["start", &name]);
    let said = c.exec(&name, &["cat", "/hello"], None, None, &[]).unwrap();
    assert_eq!(said, "built by bottle-runner\n");
    c.delete(&name);
}

fn decided_egress(c: &Contract) {
    // git.bottle.internal is routed to the services socket by the name the request asks for, and
    // answered.
    let answer = c
        .exec(
            &c.machine,
            &["wget", "-qO-", "-T", "5", "http://git.bottle.internal/x"],
            None,
            None,
            &[],
        )
        .unwrap();
    assert_eq!(answer, "answered by the service\n");
    let flows: Vec<Flow> = c
        .flows
        .lock()
        .unwrap()
        .iter()
        .filter(|f| has(&f.first, b"GET /x "))
        .cloned()
        .collect();
    assert_eq!(flows.len(), 1, "{flows:?}");
    // Where the bottle connected, the name it asked for, and the machine: what bottle-runner says first.
    let flow = &flows[0];
    assert_eq!(
        (
            flow.address.as_str(),
            flow.port,
            flow.name.as_deref(),
            flow.machine.as_deref()
        ),
        (HOST_ADDRESS, 80, Some(HOST), Some(c.machine.as_str()))
    );
    assert!(
        flow.first.starts_with(b"GET /x "),
        "{:?}",
        String::from_utf8_lossy(&flow.first)
    );

    // Public flows go direct: nothing of the services socket's.
    c.exec(
        &c.machine,
        &[
            "wget",
            "-q",
            "-T",
            "10",
            "-O",
            "/dev/null",
            "https://example.com",
        ],
        None,
        None,
        &[],
    )
    .unwrap();
    assert!(!c.flows.lock().unwrap().iter().any(|f| f.port == 443));

    // A denied flow fails at once: reset, not left to time out.
    let started = Instant::now();
    let out = c.bytes(
        &[
            "wget",
            "-q",
            "-T",
            "10",
            "-O",
            "/dev/null",
            &format!("http://{DENIED}/"),
        ],
        b"",
    );
    assert!(!out.status.success());
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
}

fn exec(c: &Contract) {
    let m = &c.machine;
    // As a user, in a directory.
    assert_eq!(
        c.exec(m, &["id", "-un"], Some("root"), None, &[])
            .unwrap()
            .trim(),
        "root"
    );
    assert_eq!(
        c.exec(
            m,
            &["sh", "-c", "echo \"$(id -un) $(pwd)\""],
            Some("nobody"),
            Some("/tmp"),
            &[]
        )
        .unwrap(),
        "nobody /tmp\n"
    );
    // The machine's environment reaches every user, and an exec's own overrides it.
    for user in [None, Some("nobody")] {
        assert_eq!(
            c.exec(m, &["sh", "-c", "echo \"$STANDIN\""], user, None, &[])
                .unwrap(),
            format!("{STANDIN}\n"),
            "{user:?}"
        );
    }
    assert_eq!(
        c.exec(
            m,
            &["sh", "-c", "echo \"$STANDIN\""],
            None,
            None,
            &[("STANDIN", "override")]
        )
        .unwrap(),
        "override\n"
    );
    // The command's status comes back.
    for status in [0, 1, 7] {
        assert_eq!(
            c.bytes(&["sh", "-c", &format!("exit {status}")], b"")
                .status
                .code(),
            Some(status)
        );
    }
    // bottle-runner's own failures say so.
    let none = format!("no-such-{m}");
    assert_eq!(c.state(&none), None);
    let failed = c.exec(&none, &["true"], None, None, &[]).unwrap_err();
    assert!(
        failed.starts_with(&format!("no machine {none}")),
        "{failed}"
    );
}

/// Snapshots and builds' output go through exec, so it carries bytes whole, both ways.
fn bytes(c: &Contract) {
    let mut blob = vec![0u8; 50_000_000];
    let mut random = fs::File::open("/dev/urandom").unwrap();
    random.read_exact(&mut blob).unwrap();
    let out = c.bytes(&["sha256sum"], &blob);
    let digest: String = sha2_hex(&blob);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout)
            .split_whitespace()
            .next()
            .unwrap(),
        digest
    );
    let out = c.bytes(&["head", "-c", "50000000", "/dev/zero"], b"");
    assert_eq!((out.status.code(), out.stdout.len()), (Some(0), 50_000_000));
    // Stdin's end reaches the command.
    assert_eq!(
        String::from_utf8_lossy(&c.bytes(&["wc", "-c"], b"abc").stdout).trim(),
        "3"
    );
}

/// A command whose output nobody reads yet holds up its own exec, and nothing else: a second exec
/// still answers (libkrun's unix proxy once waited on the full host socket, on the thread that
/// serves every vsock connection, and the VM's agent and network stopped with it), and what was
/// held up comes whole once it's read.
fn an_unread_stream_holds_up_nothing_else(c: &Contract) {
    let there = c
        .exec(
            &c.machine,
            &[
                "sh",
                "-c",
                "head -c 33554432 /dev/urandom > /tmp/held; sha256sum /tmp/held",
            ],
            None,
            None,
            &[],
        )
        .unwrap();
    let there = there.split_whitespace().next().unwrap().to_string();
    let spawn = |argv: &[&str]| {
        Command::new(&c.cli)
            .args(Contract::exec_args(
                &c.machine,
                argv,
                None,
                None,
                &[],
                false,
            ))
            .env("BOTTLE_VM_HOME", &c.home)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let mut held = spawn(&["cat", "/tmp/held"]);
    // Its pipe, and bottle-runner's reading of the agent behind it, full.
    std::thread::sleep(Duration::from_secs(3));

    let mut other = spawn(&["echo", "answered"]);
    let deadline = Instant::now() + Duration::from_secs(20);
    while other.try_wait().unwrap().is_none() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    if other.try_wait().unwrap().is_none() {
        let _ = other.kill();
        let _ = held.kill();
        panic!("an exec didn't answer in 20 s while another's output went unread");
    }
    let answered = other.wait_with_output().unwrap();
    assert_eq!(String::from_utf8_lossy(&answered.stdout), "answered\n");

    let out = held.wait_with_output().unwrap();
    assert_eq!((out.status.code(), out.stdout.len()), (Some(0), 33_554_432));
    assert_eq!(sha2_hex(&out.stdout), there);
}

fn sha2_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn tty(c: &Contract) {
    // The terminal's size, and following it.
    let resized = std::cell::Cell::new(false);
    let (out, _) = c.on_terminal(
        &["sh", "-c", "stty size; sleep 4; stty size"],
        40,
        100,
        |out, terminal| {
            if !resized.get() && has(out, b"40 100") {
                harness::resize(terminal, 30, 90);
                resized.set(true);
            }
        },
    );
    let text = String::from_utf8_lossy(&out).replace('\r', "");
    assert_eq!(
        text.lines().take(2).collect::<Vec<_>>(),
        ["40 100", "30 90"],
        "{text}"
    );

    // Ctrl-C typed interrupts the command: raw here, the terminal in the machine makes it SIGINT.
    let typed = std::cell::Cell::new(false);
    let script = "trap 'echo interrupted; exit 3' INT; echo ready; while :; do sleep 0.1; done";
    let (out, code) = c.on_terminal(&["sh", "-c", script], 24, 80, |out, mut terminal| {
        if !typed.get() && has(out, b"ready") {
            terminal.write_all(b"\x03").unwrap();
            typed.set(true);
        }
    });
    assert!(
        has(&out, b"interrupted"),
        "{}",
        String::from_utf8_lossy(&out)
    );
    assert_eq!(code, 3);
}

fn a_read_only_mount(c: &Contract) {
    assert_eq!(
        c.exec(&c.machine, &["cat", "/mnt/ro/file"], None, None, &[])
            .unwrap(),
        "from the host\n"
    );
    assert!(
        !c.bytes(&["sh", "-c", "echo x > /mnt/ro/new"], b"")
            .status
            .success()
    );
    assert!(!c.work.join("ro/new").exists());
}

fn stop_and_start_keep_the_disk(c: &Contract) {
    c.exec(
        &c.machine,
        &["sh", "-c", "echo still here > /root/marker"],
        None,
        None,
        &[],
    )
    .unwrap();
    c.ok(&["stop", &c.machine]);
    assert_ne!(c.state(&c.machine).as_deref(), Some("running"));
    c.ok(&["start", &c.machine]);
    assert_eq!(c.state(&c.machine).as_deref(), Some("running"));
    assert_eq!(
        c.exec(&c.machine, &["cat", "/root/marker"], None, None, &[])
            .unwrap(),
        "still here\n"
    );
}

/// What a file here takes up, not its length.
fn used(path: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(path).unwrap().blocks() * 512
}

/// Waits until `done`, for as long as discard reasonably takes to reach the host.
fn soon(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// A disk mounted in a machine of its own: mounted, as the machine's root is, with discard, so
/// what's deleted on either is given back here, and grown as it's mounted. Sending and receiving
/// one, and who owns it, are bottle-runner's tests' (machine.rs), as they're the same on any VM.
fn a_mounted_disk(c: &Contract, image: &str) {
    let name = format!("{}-mounted", c.machine);
    let volume = format!("{}-v", c.machine);
    let image_file = c.home.join("disks").join(format!("{volume}.ext4"));
    let disk = c.home.join("disks").join(format!("{name}.ext4"));
    c.ok(&["disk", "create", &volume, "--size", "1"]);
    c.create(&name, image, &[], &[], 1, &[(&volume, "/data")]);
    c.ok(&["start", &name]);
    let sh = |script: &str| {
        c.exec(&name, &["sh", "-c", script], Some("root"), None, &[])
            .unwrap_or_else(|e| panic!("{script}: {e}"))
    };
    let mounts = sh("cat /proc/mounts");
    let data = mounts
        .lines()
        .find(|l| l.contains(" /data "))
        .unwrap_or_else(|| panic!("{mounts}"));
    assert!(data.contains("discard"), "{mounts}");
    // Both disks give back what's deleted on them.
    for (dir, file) in [("/data", &image_file), ("/root", &disk)] {
        let before = used(file);
        sh(&format!(
            "head -c 200000000 /dev/urandom > {dir}/big && sync"
        ));
        assert!(
            used(file) > before + (150 << 20),
            "{dir}: {} after {before}",
            used(file)
        );
        sh(&format!("rm {dir}/big && sync"));
        soon(
            &format!("{dir}'s disk given back what was deleted on it"),
            || used(file) < before + (50 << 20),
        );
    }
    sh("echo kept > /data/kept");
    c.ok(&["stop", &name]);
    // Grown as it's next mounted.
    c.ok(&["disk", "grow", &volume, "--size", "2"]);
    c.ok(&["start", &name]);
    let size: u64 = sh("df -k /data | tail -1 | awk '{print $2}'")
        .trim()
        .parse()
        .unwrap();
    assert!(size > 1800 * 1024, "{size} KiB");
    assert_eq!(sh("cat /data/kept"), "kept\n");
    c.delete(&name);
    c.ok(&["disk", "rm", &volume]);
}
